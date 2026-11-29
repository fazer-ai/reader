import { afterEach, describe, expect, test } from "bun:test";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import {
  checkCoverage,
  debianProvenance,
  homebrewProvenance,
  msiProvenance,
  parsePrintUris,
  ProvenanceError,
  resolveMirrorUri,
  type Provenance,
} from "../../scripts/ci/gpl/lib";
import { packSourceAsset } from "../../scripts/ci/source-asset";

const root = resolve(import.meta.dir, "../..");
const workflow = readFileSync(
  join(root, ".github/workflows/build.yml"),
  "utf8",
);
const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true });
});
const tempDir = () => {
  const dir = mkdtempSync(join(tmpdir(), "gpl-"));
  dirs.push(dir);
  return dir;
};

const formula = (name: string, version: string, extra: object = {}) => ({
  name,
  versions: { stable: version },
  revision: 0,
  urls: {
    stable: {
      url: `https://github.com/espeak-ng/${name}/archive/refs/tags/${version}.tar.gz`,
      checksum: "ab".repeat(32),
    },
  },
  tap_git_head: "e1f90b3",
  ruby_source_path: `Formula/${name[0]}/${name}.rb`,
  patches: [],
  ...extra,
});

describe("Homebrew provenance", () => {
  const copied = {
    "espeak-ng": "/opt/homebrew/Cellar/espeak-ng/1.52.0/bin/espeak-ng",
    "libespeak-ng.1.dylib":
      "/opt/homebrew/Cellar/espeak-ng/1.52.0/lib/libespeak-ng.1.dylib",
    "libpcaudio.0.dylib":
      "/opt/homebrew/Cellar/pcaudiolib/1.3/lib/libpcaudio.0.dylib",
  };

  test("names the keg, recipe and source archive of each file", () => {
    const p = homebrewProvenance(copied, (name) =>
      name === "espeak-ng" ? formula(name, "1.52.0") : formula(name, "1.3"),
    );
    expect(
      p.components.map((c) => [c.name, c.packageVersion, c.files]),
    ).toEqual([
      ["eSpeak NG", "1.52.0", ["espeak-ng", "libespeak-ng.1.dylib"]],
      ["pcaudiolib", "1.3", ["libpcaudio.0.dylib"]],
    ]);
    expect(p.components[0].recipe).toBe(
      "https://github.com/Homebrew/homebrew-core/blob/e1f90b3/Formula/e/espeak-ng.rb",
    );
    expect(p.components[0].sources[0]).toEqual({
      file: "espeak-ng-1.52.0.tar.gz",
      url: "https://github.com/espeak-ng/espeak-ng/archive/refs/tags/1.52.0.tar.gz",
      digest: `sha256:${"ab".repeat(32)}`,
    });
  });

  test("a keg other than the one the formula describes fails", () => {
    expect(() =>
      homebrewProvenance(copied, (name) =>
        formula(name, name === "espeak-ng" ? "1.53.0" : "1.3"),
      ),
    ).toThrow(ProvenanceError);
  });

  test("a formula revision is part of the keg name", () => {
    const revised = {
      "espeak-ng": "/opt/homebrew/Cellar/espeak-ng/1.52.0_1/bin/espeak-ng",
    };
    const p = homebrewProvenance(revised, (name) =>
      formula(name, "1.52.0", { revision: 1 }),
    );
    expect(p.components[0].packageVersion).toBe("1.52.0_1");
  });

  test("patches, missing checksums and files outside a Cellar fail", () => {
    const one = { "espeak-ng": copied["espeak-ng"] };
    expect(() =>
      homebrewProvenance(one, (n) =>
        formula(n, "1.52.0", { patches: [{ url: "x" }] }),
      ),
    ).toThrow(ProvenanceError);
    expect(() =>
      homebrewProvenance(one, (n) =>
        formula(n, "1.52.0", { urls: { stable: { url: "u" } } }),
      ),
    ).toThrow(ProvenanceError);
    expect(() =>
      homebrewProvenance({ "espeak-ng": "/usr/local/bin/espeak-ng" }, (n) =>
        formula(n, "1.52.0"),
      ),
    ).toThrow(ProvenanceError);
  });
});

describe("Debian provenance", () => {
  // Real `apt-get source --print-uris` output on Ubuntu 24.04 (noble).
  const printUris = [
    "'http://ports.ubuntu.com/ubuntu-ports/pool/main/e/espeak-ng/espeak-ng_1.51%2bdfsg-12build1.dsc' espeak-ng_1.51+dfsg-12build1.dsc 2731 SHA512:836abbb47efc286b5c9f6b283b50ebae3e5b525a4570db981d382003c8e07aadf527d5856c73caaa08fdb4ab578fd45962730718154fb997672d321e36f7ae33",
    "'http://ports.ubuntu.com/ubuntu-ports/pool/main/e/espeak-ng/espeak-ng_1.51%2bdfsg.orig.tar.gz' espeak-ng_1.51+dfsg.orig.tar.gz 12985129 SHA512:8dc781a76c229b912b0c9718fc2e960d17457a14ac3b37e3310b9d0076493e71a8ed3d71072e8445e2b44446acec962a741c054cf3170628a79b68b3652127d9",
    "'http://ports.ubuntu.com/ubuntu-ports/pool/main/e/espeak-ng/espeak-ng_1.51%2bdfsg-12build1.debian.tar.xz' espeak-ng_1.51+dfsg-12build1.debian.tar.xz 51348 SHA512:320941032b9773750d14b236fb162f8b2348c836815b839de9ac20453b2bf7733edba28e2d5cf5c63ebb84bc604a1371d979b289bdfe3a680a91e741af5de012",
  ].join("\n");
  const fakeRun =
    (overrides: Record<string, string> = {}) =>
    (cmd: string[]) => {
      const key = cmd.join(" ");
      for (const [prefix, out] of Object.entries(overrides))
        if (key.startsWith(prefix)) return out;
      if (key === "dpkg -S /usr/bin/espeak-ng")
        return "espeak-ng: /usr/bin/espeak-ng\n";
      if (key === "dpkg -S /usr/lib/x86_64-linux-gnu/libespeak-ng.so.1.1.51") {
        throw new Error("not found");
      }
      if (key === "dpkg -S /lib/x86_64-linux-gnu/libespeak-ng.so.1.1.51") {
        return "libespeak-ng1:amd64: /lib/x86_64-linux-gnu/libespeak-ng.so.1.1.51\n";
      }
      if (key.startsWith("dpkg-query")) {
        return "espeak-ng\t1.51+dfsg-12build1\t1.51+dfsg-12build1\t1.51+dfsg";
      }
      if (key.startsWith("apt-get source --print-uris")) return printUris;
      throw new Error(`unexpected ${key}`);
    };

  test("finds the owning package and the exact source package with its patches", () => {
    const p = debianProvenance(
      {
        "espeak-ng": "/usr/bin/espeak-ng",
        "libespeak-ng.so.1": "/usr/lib/x86_64-linux-gnu/libespeak-ng.so.1.1.51",
      },
      fakeRun(),
    );
    expect(p.components).toHaveLength(1);
    const c = p.components[0];
    expect(c.files).toEqual(["espeak-ng", "libespeak-ng.so.1"]);
    expect(c.packageVersion).toBe("1.51+dfsg-12build1");
    expect(c.upstreamVersion).toBe("1.51+dfsg");
    expect(c.recipe).toBe(
      "https://launchpad.net/ubuntu/+source/espeak-ng/1.51+dfsg-12build1",
    );
    expect(c.sources.map((s) => s.file)).toEqual([
      "espeak-ng_1.51+dfsg-12build1.dsc",
      "espeak-ng_1.51+dfsg.orig.tar.gz",
      "espeak-ng_1.51+dfsg-12build1.debian.tar.xz",
    ]);
  });

  test("no source package (deb-src off) or no owner fails", () => {
    expect(() =>
      debianProvenance(
        { "espeak-ng": "/usr/bin/espeak-ng" },
        fakeRun({ "apt-get source": "" }),
      ),
    ).toThrow(ProvenanceError);
    expect(() =>
      debianProvenance({ "espeak-ng": "/opt/espeak-ng" }, (cmd) => {
        if (cmd[0] === "dpkg") throw new Error("no path found");
        return "";
      }),
    ).toThrow(ProvenanceError);
  });

  // GitHub's x64 Ubuntu runners point apt at a mirror list, so
  // `apt-get source --print-uris` prints a "mirror+file:" URI that fetch
  // cannot download.
  describe("mirror+file URIs", () => {
    const mirrorList = [
      "# comment",
      "http://azure.archive.ubuntu.com/ubuntu/\tpriority:1",
      "https://archive.ubuntu.com/ubuntu/\tpriority:2",
      "https://security.ubuntu.com/ubuntu/\tpriority:3",
      "",
    ].join("\n");
    const read = (path: string) => {
      if (path === "/etc/apt/apt-mirrors.txt") return mirrorList;
      throw new Error(`ENOENT ${path}`);
    };
    const mirrored =
      "mirror+file:/etc/apt/apt-mirrors.txt/pool/main/e/espeak-ng/espeak-ng_1.51%2bdfsg-12build1.dsc";

    test("resolve to the canonical Ubuntu archive in the list", () => {
      expect(resolveMirrorUri(mirrored, read)).toBe(
        "https://archive.ubuntu.com/ubuntu/pool/main/e/espeak-ng/espeak-ng_1.51%2bdfsg-12build1.dsc",
      );
    });

    test("fall back to the first mirror when no canonical one is listed", () => {
      const only = (path: string) =>
        path === "/etc/apt/apt-mirrors.txt"
          ? "http://mirror.example/ubuntu\n"
          : read(path);
      expect(resolveMirrorUri(mirrored, only)).toBe(
        "http://mirror.example/ubuntu/pool/main/e/espeak-ng/espeak-ng_1.51%2bdfsg-12build1.dsc",
      );
    });

    test("leave plain URIs alone and fail on an unreadable or empty list", () => {
      const plain = "http://ports.ubuntu.com/ubuntu-ports/pool/x.dsc";
      expect(resolveMirrorUri(plain, read)).toBe(plain);
      expect(() =>
        resolveMirrorUri("mirror+file:/nowhere/pool/x.dsc", read),
      ).toThrow(ProvenanceError);
      expect(() => resolveMirrorUri(mirrored, () => "# nothing\n")).toThrow(
        ProvenanceError,
      );
    });

    test("debianProvenance records downloadable URIs", () => {
      const p = debianProvenance(
        { "espeak-ng": "/usr/bin/espeak-ng" },
        fakeRun({
          "apt-get source": printUris.replaceAll(
            "http://ports.ubuntu.com/ubuntu-ports/",
            "mirror+file:/etc/apt/apt-mirrors.txt/",
          ),
        }),
        read,
      );
      for (const s of p.components[0].sources) {
        expect(s.url).toStartWith("https://archive.ubuntu.com/ubuntu/pool/");
      }
    });
  });

  test("parses apt-get source --print-uris lines", () => {
    expect(parsePrintUris(printUris)[1]).toEqual({
      file: "espeak-ng_1.51+dfsg.orig.tar.gz",
      url: "http://ports.ubuntu.com/ubuntu-ports/pool/main/e/espeak-ng/espeak-ng_1.51%2bdfsg.orig.tar.gz",
      digest:
        "sha512:8dc781a76c229b912b0c9718fc2e960d17457a14ac3b37e3310b9d0076493e71a8ed3d71072e8445e2b44446acec962a741c054cf3170628a79b68b3652127d9",
    });
  });
});

describe("MSI provenance", () => {
  const pin = {
    version: "1.51",
    msiUrl:
      "https://github.com/espeak-ng/espeak-ng/releases/download/1.51/espeak-ng-X64.msi",
    msiSha256: "aa".repeat(32),
    sourceUrl:
      "https://github.com/espeak-ng/espeak-ng/archive/refs/tags/1.51.tar.gz",
    sourceSha256: "bb".repeat(32),
  };

  test("the pinned MSI gives the upstream source of its version", () => {
    const p = msiProvenance(
      ["espeak-ng.exe", "libespeak-ng.dll"],
      "x.msi",
      pin,
      () => pin.msiSha256,
    );
    expect(p.components[0].sources).toEqual([
      {
        file: "espeak-ng-1.51.tar.gz",
        url: pin.sourceUrl,
        digest: `sha256:${"bb".repeat(32)}`,
      },
    ]);
  });

  test("a different MSI, or a pcaudiolib file, fails", () => {
    expect(() =>
      msiProvenance(["espeak-ng.exe"], "x.msi", pin, () => "cc".repeat(32)),
    ).toThrow(ProvenanceError);
    expect(() =>
      msiProvenance(
        ["espeak-ng.exe", "libpcaudio.dll"],
        "x.msi",
        pin,
        () => pin.msiSha256,
      ),
    ).toThrow(ProvenanceError);
  });
});

const provenance: Provenance = homebrewProvenance(
  {
    "espeak-ng": "/opt/homebrew/Cellar/espeak-ng/1.52.0/bin/espeak-ng",
    "libespeak-ng.1.dylib":
      "/opt/homebrew/Cellar/espeak-ng/1.52.0/lib/libespeak-ng.1.dylib",
    "libpcaudio.0.dylib":
      "/opt/homebrew/Cellar/pcaudiolib/1.3/lib/libpcaudio.0.dylib",
  },
  (name) => formula(name, name === "espeak-ng" ? "1.52.0" : "1.3"),
);

const RELEASE = "https://github.com/fazer-ai/reader/releases/download/v1.0.0";
const PREFIX = "fazer-ai-reader_1.0.0_aarch64-apple-darwin";

describe("source asset names", () => {
  // A sources directory as fetch-gpl-sources.ts leaves it.
  const sourcesDir = (packageVersion: string, archive = "upstream bytes") => {
    const dir = tempDir();
    writeFileSync(join(dir, "espeak-ng-1.52.0.tar.gz"), archive);
    writeFileSync(
      join(dir, "PROVENANCE.json"),
      `${JSON.stringify({ ...provenance, components: provenance.components.map((c) => ({ ...c, packageVersion })) }, null, 2)}\n`,
    );
    return dir;
  };
  const named = (
    dir: string,
    kind: "gpl-sources" | "appimage-sources" = "gpl-sources",
  ) => {
    const out = tempDir();
    return packSourceAsset(dir, PREFIX, kind, out);
  };

  test("are named after the SHA-256 of the packed tar, so a rerun gets the same name", () => {
    const one = named(sourcesDir("1.52.0"));
    const two = named(sourcesDir("1.52.0"));
    expect(one.name).toMatch(
      /^fazer-ai-reader_1\.0\.0_aarch64-apple-darwin_gpl-sources-[0-9a-f]{12}\.tar$/,
    );
    expect(two.name).toBe(one.name);
    expect(readFileSync(two.path).equals(readFileSync(one.path))).toBe(true);
    expect(basename(one.path)).toBe(one.name);
  });

  test("a formula revision with the same upstream archive gets another name", () => {
    // Homebrew bumps espeak-ng 1.52.0 to 1.52.0_1: same tarball, other provenance.
    expect(named(sourcesDir("1.52.0_1")).name).not.toBe(
      named(sourcesDir("1.52.0")).name,
    );
    expect(named(sourcesDir("1.52.0"), "appimage-sources").name).toContain(
      "_appimage-sources-",
    );
  });
});

describe("bundle-espeak-licenses.ts", () => {
  const ASSET_URL = `${RELEASE}/${PREFIX}_gpl-sources-0123456789ab.tar`;
  const bundle = (files: string[], extra = ["--asset-url", ASSET_URL]) => {
    const dir = tempDir();
    const dest = join(dir, "espeak-ng");
    mkdirSync(dest);
    for (const f of files) writeFileSync(join(dest, f), "");
    const prov = join(dir, "provenance.json");
    writeFileSync(prov, JSON.stringify(provenance));
    const result = Bun.spawnSync(
      [
        "bun",
        join(root, "scripts/ci/bundle-espeak-licenses.ts"),
        dest,
        prov,
        ...extra,
      ],
      {
        stderr: "pipe",
      },
    );
    return { dest, result };
  };

  test("writes the license texts, SOURCE.txt and PROVENANCE.json", () => {
    const { dest, result } = bundle([
      "espeak-ng",
      "libespeak-ng.1.dylib",
      "libpcaudio.0.dylib",
    ]);
    expect(result.exitCode).toBe(0);
    const gpl = readFileSync(join(root, "licenses/espeak-ng/COPYING"), "utf8");
    expect(readFileSync(join(dest, "COPYING"), "utf8")).toBe(gpl);
    expect(readFileSync(join(dest, "COPYING.pcaudiolib"), "utf8")).toBe(gpl);
    for (const f of ["COPYING.BSD2", "COPYING.UCD", "COPYING.APACHE"]) {
      expect(existsSync(join(dest, f))).toBe(true);
    }
    const source = readFileSync(join(dest, "SOURCE.txt"), "utf8");
    expect(source).toContain("eSpeak NG 1.52.0");
    expect(source).toContain(
      "https://github.com/espeak-ng/espeak-ng/archive/refs/tags/1.52.0.tar.gz",
    );
    expect(source).toContain(`sha256:${"ab".repeat(32)}`);
    expect(source).toContain("install_name_tool");
    // The release asset of this build holds the sources, data included.
    const data = JSON.parse(
      readFileSync(join(root, "licenses/espeak-ng-data/source.json"), "utf8"),
    );
    expect(source).toContain(ASSET_URL);
    expect(source).toContain(`eSpeak NG data ${data.version}`);
    expect(source).toContain(data.url);
    expect(source).toContain(data.digest);
    expect(
      JSON.parse(readFileSync(join(dest, "PROVENANCE.json"), "utf8")),
    ).toEqual(provenance);
  });

  test("a bundled library without provenance fails and writes nothing", () => {
    const { dest, result } = bundle([
      "espeak-ng",
      "libespeak-ng.1.dylib",
      "libother.dylib",
    ]);
    expect(result.exitCode).not.toBe(0);
    expect(existsSync(join(dest, "COPYING"))).toBe(false);
  });

  test("without the release asset URL it fails and writes nothing", () => {
    const { dest, result } = bundle(
      ["espeak-ng", "libespeak-ng.1.dylib", "libpcaudio.0.dylib"],
      [],
    );
    expect(result.exitCode).not.toBe(0);
    expect(existsSync(join(dest, "SOURCE.txt"))).toBe(false);
  });

  test("checkCoverage ignores the license and provenance files", () => {
    expect(() =>
      checkCoverage(
        ["espeak-ng", "libespeak-ng.1.dylib", "COPYING", "SOURCE.txt"],
        provenance,
      ),
    ).not.toThrow();
  });
});

describe("build.yml", () => {
  const steps = workflow.split(/\n(?= {6}- name: )/);
  const step = (name: string) => {
    const found = steps.find((s) => s.includes(`- name: ${name}`));
    expect(found).toBeDefined();
    return found!;
  };

  test("macOS records provenance before relocating and smoke-tests after signing", () => {
    const mac = step("Bundle espeak-ng binary (macOS)");
    const provenanceAt = mac.indexOf("espeak-provenance.ts homebrew");
    expect(provenanceAt).toBeGreaterThan(0);
    expect(provenanceAt).toBeLessThan(mac.indexOf("install_name_tool -change"));
    const smokeAt = mac.lastIndexOf('"$DEST/espeak-ng" --path=');
    expect(smokeAt).toBeGreaterThan(mac.lastIndexOf("codesign --force"));
    expect(mac).toContain("codesign --force --sign -");
  });

  // The runner image can ship a package version the archive has since
  // superseded (elfutils 0.190-1.1ubuntu0.1 on the ARM64 image in nov/2026),
  // and then `apt-get source pkg=<installed version>` finds nothing.
  test("Ubuntu upgrades the installed packages to the index before the build", () => {
    const ubuntu = step("Bundle espeak-ng binary (Ubuntu)");
    const debSrc = ubuntu.indexOf(
      "deb-src/' /etc/apt/sources.list.d/ubuntu.sources",
    );
    const update = ubuntu.indexOf("sudo apt-get update", debSrc);
    const upgrade = ubuntu.indexOf("apt-get upgrade", update);
    expect(debSrc).toBeGreaterThan(0);
    expect(update).toBeGreaterThan(debSrc);
    expect(upgrade).toBeGreaterThan(update);
    expect(ubuntu.indexOf("apt-get install -y espeak-ng")).toBeGreaterThan(
      upgrade,
    );
    expect(
      steps.findIndex((s) =>
        s.includes("- name: Bundle espeak-ng binary (Ubuntu)"),
      ),
    ).toBeLessThan(
      steps.findIndex((s) => s.includes("- name: Build with Tauri")),
    );
  });

  test("every platform records provenance, writes the licenses and runs espeak-ng", () => {
    for (const [name, origin] of [
      ["Bundle espeak-ng binary (macOS)", "homebrew"],
      ["Bundle espeak-ng binary (Ubuntu)", "debian"],
      ["Record espeak-ng provenance (Windows)", "msi"],
    ]) {
      const s = step(name);
      expect(s).toContain(`espeak-provenance.ts ${origin}`);
      // The notices are written after the sources tar exists and is named.
      expect(s).not.toContain("bundle-espeak-licenses.ts");
      expect(s).toMatch(/espeak-ng(\.exe)?" --path=src-tauri\/resources/);
    }
    const order = [
      "Record espeak-ng provenance (Windows)",
      "Collect GPL sources",
      "Write the eSpeak NG licenses",
      "Build with Tauri",
    ].map((n) => steps.findIndex((s) => s.includes(`- name: ${n}`)));
    expect(order.every((i) => i >= 0)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    expect(step("Write the eSpeak NG licenses")).toContain(
      'bundle-espeak-licenses.ts "$DEST" "$RUNNER_TEMP/gpl/provenance.json" --asset-url "$RELEASE_DOWNLOAD/$GPL_SOURCES_ASSET"',
    );
    expect(step("Bundle espeak-ng binary (Ubuntu)")).toContain("deb-src");
    expect(step("Bundle espeak-ng binary (Windows)")).toContain(
      "ESPEAK_MSI_SHA256",
    );
    expect(workflow).toMatch(/ESPEAK_MSI_SHA256: [0-9a-f]{64}/);
    expect(workflow).toMatch(/ESPEAK_SOURCE_SHA256: [0-9a-f]{64}/);
  });

  test("every installer is finished and verified before anything is uploaded", () => {
    const order = [
      "Record espeak-ng provenance (Windows)",
      "Collect GPL sources",
      "Install FUSE for AppImage processing",
      "Build with Tauri",
      "Verify every installer",
      "Upload to the release",
      "Upload artifacts (macOS)",
    ].map((n) => steps.findIndex((s) => s.includes(`- name: ${n}`)));
    expect(order.every((i) => i >= 0)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    // tauri-action only builds: nothing reaches the release before the check.
    const build = step("Build with Tauri");
    expect(build).not.toMatch(/releaseId|tagName|releaseName|GITHUB_TOKEN/);
    expect(build).toContain(
      "tauriScript: ${{ contains(inputs.platform, 'ubuntu') && 'bash scripts/ci/tauri-linux.sh' || '' }}",
    );
    const verify = step("Verify every installer");
    for (const kind of [
      "dmg",
      "macos",
      "deb",
      "rpm",
      "appimage",
      "msi",
      "nsis",
    ])
      expect(verify).toContain(`/bundle/${kind}/`);
    expect(verify).toContain("verify-bundle.ts");
    expect(verify).toContain('--sources "$RUNNER_TEMP/gpl/$GPL_SOURCES_ASSET"');
    expect(verify).toContain("--appimage-sources");
    const upload = step("Upload to the release");
    expect(upload).toContain("inputs.release-id != ''");
    expect(upload).toContain("installers.txt");
    // Sources first, never replaced, then the manifest, then the installers.
    const at = (needle: string) => {
      const i = upload.indexOf(needle);
      expect(i, needle).toBeGreaterThan(0);
      return i;
    };
    expect(upload).toContain('SOURCES=("$RUNNER_TEMP/gpl/$GPL_SOURCES_ASSET")');
    expect(upload).toContain(
      'SOURCES+=("$RUNNER_TEMP/gpl/$APPIMAGE_SOURCES_ASSET")',
    );
    expect(at('--immutable "${SOURCES[@]}"')).toBeLessThan(
      at("release-manifest.ts"),
    );
    expect(at("release-manifest.ts")).toBeLessThan(at('"${INSTALLERS[@]}"'));
  });

  test("upload-artifact inputs parse to a path list and a number", () => {
    const parsed = Bun.YAML.parse(workflow) as {
      jobs: Record<
        string,
        {
          steps: Array<{
            name?: string;
            uses?: string;
            with?: Record<string, unknown>;
          }>;
        }
      >;
    };
    const uploads = Object.values(parsed.jobs)
      .flatMap((j) => j.steps)
      .filter((s) => s.uses?.startsWith("actions/upload-artifact"));
    expect(uploads.length).toBe(3);
    for (const s of uploads) {
      expect(typeof s.with?.["retention-days"], s.name).toBe("number");
      expect(String(s.with?.path), s.name).toContain(
        "${{ runner.temp }}/gpl/*.tar",
      );
    }
  });

  test("the release is checked before it can be published", () => {
    const release = Bun.YAML.parse(
      readFileSync(join(root, ".github/workflows/release.yml"), "utf8"),
    ) as {
      jobs: Record<
        string,
        { needs?: string[]; steps?: Array<{ run?: string }> }
      >;
    };
    const check = release.jobs["check-sources"];
    expect(check).toBeDefined();
    expect(check.needs).toEqual(["prepare", "create-release", "publish-tauri"]);
    expect(JSON.stringify(check.steps)).toContain("release-manifest.ts check");
    // One publish workflow with every gate: public repository, SemVer and
    // newer version (ci-release), installers and their sources (this one).
    const publish = Bun.YAML.parse(
      readFileSync(join(root, ".github/workflows/publish-release.yml"), "utf8"),
    ) as {
      jobs: Record<string, { steps: Array<{ name?: string; run?: string }> }>;
    };
    const steps = Object.values(publish.jobs)[0].steps;
    const at = (name: string) => {
      const i = steps.findIndex((s) => s.name === name);
      expect(i, name).toBeGreaterThanOrEqual(0);
      return i;
    };
    const publishAt = at("Publish the draft");
    for (const gate of [
      "Validate the version",
      "Refuse while the repository is private",
      "Refuse a version that is not newer than the latest release",
      "Verify the draft's latest.json and installers",
      "Check every installer has its sources",
    ])
      expect(at(gate)).toBeLessThan(publishAt);
    expect(steps[at("Check every installer has its sources")].run).toContain(
      "release-manifest.ts check",
    );
  });

  test("the updater archive is verified and uploaded under the name latest.json expects", () => {
    expect(step("Verify every installer")).toContain(
      '"*/bundle/macos/*.app.tar.gz"',
    );
    const upload = step("Upload to the release");
    expect(upload).toContain('_${ARCH%%-*}.app.tar.gz"');
    expect(upload).toContain('SIGNATURES+=("$f.sig")');
    expect(upload).toContain(
      'release-manifest.ts write --out "$MANIFEST" \\\n            --target "${{ inputs.target }}"',
    );
    // The manifest records the digest of each source tar, so it gets the files.
    expect(upload).toContain('--gpl "$RUNNER_TEMP/gpl/$GPL_SOURCES_ASSET"');
    expect(upload).toContain(
      'APPIMAGE=(--appimage "$RUNNER_TEMP/gpl/$APPIMAGE_SOURCES_ASSET")',
    );
  });

  test("the GPL sources become a release asset named after the build", () => {
    const names = step("Name the source assets");
    expect(names).toContain(
      "SOURCE_ASSET_PREFIX=fazer-ai-reader_${VERSION}_${TARGET}",
    );
    expect(names).toContain("releases/download/v${VERSION}");
    const collect = step("Collect GPL sources");
    expect(collect).toContain("uses: ./.github/actions/gpl-sources");
    expect(collect).toContain("prefix: ${{ env.SOURCE_ASSET_PREFIX }}");
    expect(collect).toContain("kind: gpl-sources");
    const action = readFileSync(
      join(root, ".github/actions/gpl-sources/action.yml"),
      "utf8",
    );
    // The action packs the tar, names it by its SHA-256 and exports the name.
    expect(action).toContain("source-asset.ts");
    expect(action).toContain("--env-out");
    expect(action).not.toContain("upload-artifact");
    expect(action).not.toContain("retention-days");
    expect(action).not.toContain("tar -cf");
  });

  test("the AppImage keeps GStreamer and carries its notices and sources", () => {
    const conf = JSON.parse(
      readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8"),
    );
    // The webview plays the history audio (<audio>), which needs GStreamer.
    expect(conf.bundle.linux.appimage.bundleMediaFramework).toBe(true);
    const post = readFileSync(join(root, "scripts/ci/tauri-linux.sh"), "utf8");
    const at = (needle: string) => {
      const i = post.indexOf(needle);
      expect(i, needle).toBeGreaterThan(0);
      return i;
    };
    // Inventory, then the sources tar (named by its SHA-256), then the
    // notices that point at it, then the repack, then the signature.
    const inventory = 'bun "$root/scripts/ci/appimage-licenses.ts" inventory';
    const asset = 'bun "$root/scripts/ci/source-asset.ts"';
    const notices = 'bun "$root/scripts/ci/appimage-licenses.ts" notices';
    expect(at("--appimage-extract")).toBeLessThan(at(inventory));
    expect(at(inventory)).toBeLessThan(at(asset));
    expect(at(asset)).toBeLessThan(at(notices));
    expect(at(notices)).toBeLessThan(at('"./$tool" --no-appstream'));
    expect(at('"./$tool" --no-appstream')).toBeLessThan(
      at("bun tauri signer sign"),
    );
    expect(post).toContain('--prefix "${SOURCE_ASSET_PREFIX:?}"');
    expect(post).toContain("--kind appimage-sources");
    expect(post).toContain("--without-espeak-data");
    expect(post).toContain('--env-out "${GITHUB_ENV:?}"');
    expect(post).toContain('--asset-url "${RELEASE_DOWNLOAD:?}/$asset"');
    expect(workflow).not.toContain("- name: Collect AppImage sources");
  });

  test("building and publishing a release never run at the same time", () => {
    const group = (file: string) =>
      (
        Bun.YAML.parse(
          readFileSync(join(root, ".github/workflows", file), "utf8"),
        ) as { concurrency?: { group: string; "cancel-in-progress": boolean } }
      ).concurrency;
    const release = group("release.yml");
    const publish = group("publish-release.yml");
    expect(release?.group).toBe("release-${{ github.repository }}");
    expect(publish).toEqual(release);
    expect(release?.["cancel-in-progress"]).toBe(false);
  });
});

describe("pack-sources.ts", () => {
  test("the same files give the same tar, byte for byte, that tar reads back", () => {
    const pack = (dir: string, out: string) =>
      Bun.spawnSync(
        ["bun", join(root, "scripts/ci/pack-sources.ts"), dir, out],
        { stderr: "pipe" },
      );
    const a = tempDir();
    const b = tempDir();
    // Same content, written in a different order and at different times.
    writeFileSync(join(a, "z.tar.gz"), "zz");
    writeFileSync(join(a, "PROVENANCE.json"), "{}\n");
    writeFileSync(join(b, "PROVENANCE.json"), "{}\n");
    Bun.spawnSync(["touch", "-t", "200001010000", join(b, "PROVENANCE.json")]);
    writeFileSync(join(b, "z.tar.gz"), "zz");
    const outA = join(tempDir(), "a.tar");
    const outB = join(tempDir(), "b.tar");
    expect(pack(a, outA).exitCode).toBe(0);
    expect(pack(b, outB).exitCode).toBe(0);
    expect(readFileSync(outA).equals(readFileSync(outB))).toBe(true);
    const listed = Bun.spawnSync(["tar", "-tf", outA]).stdout.toString();
    expect(listed.trim().split("\n")).toEqual(["PROVENANCE.json", "z.tar.gz"]);
    const x = tempDir();
    expect(Bun.spawnSync(["tar", "-xf", outA, "-C", x]).exitCode).toBe(0);
    expect(readFileSync(join(x, "z.tar.gz"), "utf8")).toBe("zz");
  });
});
