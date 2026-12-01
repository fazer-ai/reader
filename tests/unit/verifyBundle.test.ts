import { afterEach, describe, expect, test } from "bun:test";
import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  checkMacSignature,
  checkMinimumMacos,
  checkRpathLibraries,
  compareMacos,
  machoMinos,
  rpaths,
  rpathLibraries,
  findApp,
  findResources,
  checkUpdaterMembers,
  checkSingleGzipMember,
  isMacArtifact,
  macApp,
  parseArgs,
  parseSums,
  tarExtract,
  unpack,
  verifyResources,
  VerifyError,
} from "../../scripts/release/verify-bundle";

const root = resolve(import.meta.dir, "../..");
const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true });
});

const source = {
  file: "espeak-ng-1.51.tar.gz",
  url: "https://example.invalid/espeak.tar.gz",
};
const sourceBytes = Buffer.from("source archive");
const data = JSON.parse(
  readFileSync(join(root, "licenses/espeak-ng-data/source.json"), "utf8"),
);
const dataBytes = Buffer.from("data source archive");
const ASSET = "fazer-ai-reader_1.0.0_aarch64-apple-darwin_gpl-sources.tar";
const appLicense = readFileSync(join(root, "LICENSE"), "utf8");
const onnxLicense = readFileSync(
  join(root, "licenses/onnxruntime/1.23.2/LICENSE"),
  "utf8",
);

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
  // The notices the build generated, and the copy the installer carries.
  const noticesText = `fazer.ai reader: third-party software notices\n${appLicense}\neSpeak NG data\nMPL-2.0 crates\nONNX Runtime 1.23.2\n${onnxLicense}\nRust crates compiled\n`;
  const notices = join(dir, "generated-THIRD-PARTY-NOTICES.txt");
  writeFileSync(notices, noticesText);
  writeFileSync(join(resources, "THIRD-PARTY-NOTICES.txt"), noticesText);
  const espeak = join(resources, "espeak-ng");
  for (const f of ["espeak-ng", "libespeak-ng.1.dylib"]) {
    writeFileSync(join(espeak, f), "");
  }
  for (const f of [
    "COPYING",
    "COPYING.APACHE",
    "COPYING.BSD2",
    "COPYING.UCD",
  ]) {
    cpSync(join(root, "licenses/espeak-ng", f), join(espeak, f));
  }
  writeFileSync(
    join(espeak, "SOURCE.txt"),
    `Source: https://github.com/fazer-ai/reader/releases/download/v1.0.0/${ASSET}\n`,
  );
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
  const sources = join(dir, ASSET);
  mkdirSync(sources);
  writeFileSync(join(sources, source.file), sourceBytes);
  writeFileSync(join(sources, data.file), dataBytes);
  const dataDigest = createHash("sha256").update(dataBytes).digest("hex");
  return { dir, resources, sources, dataDigest, notices };
}

const runs = { code: 0, out: "t'EstSy\n" };
const ok = { run: () => runs, resolvable: async () => true };
/** The data source digest the fake archive carries, in place of the real one. */
const withData = (f: { dataDigest: string; notices: string }) => ({
  ...ok,
  notices: f.notices,
  dataSource: { ...data, digest: `sha256:${f.dataDigest}` },
});

describe("verify-bundle", () => {
  test("a complete installer passes, with sources attached or reachable", async () => {
    const f = fakeInstaller();
    expect(findResources(f.dir)).toBe(f.resources);
    await verifyResources(f.resources, { ...withData(f), sources: f.sources });
    await verifyResources(f.resources, ok);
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
        "COPYING.BSD2 missing",
        (f) => rmSync(join(f.resources, "espeak-ng/COPYING.BSD2")),
      ],
      [
        "COPYING changed",
        (f) =>
          writeFileSync(join(f.resources, "espeak-ng/COPYING"), "not the GPL"),
      ],
      [
        "ONNX MIT text removed, heading kept",
        (f) => {
          const path = join(f.resources, "THIRD-PARTY-NOTICES.txt");
          writeFileSync(
            path,
            readFileSync(path, "utf8").replace(onnxLicense, ""),
          );
        },
      ],
      [
        "app license missing from the notices",
        (f) => {
          for (const path of [
            join(f.resources, "THIRD-PARTY-NOTICES.txt"),
            f.notices,
          ])
            writeFileSync(
              path,
              readFileSync(path, "utf8").replace(appLicense, ""),
            );
        },
      ],
      [
        "uncovered lib",
        (f) => writeFileSync(join(f.resources, "espeak-ng/libx.dylib"), ""),
      ],
      ["source file", (f) => rmSync(join(f.sources, source.file))],
      [
        "source digest",
        (f) => writeFileSync(join(f.sources, source.file), "other"),
      ],
      ["data source", (f) => rmSync(join(f.sources, data.file))],
      [
        "data source digest",
        (f) => writeFileSync(join(f.sources, data.file), "other"),
      ],
      [
        "SOURCE.txt names another build's asset",
        (f) =>
          writeFileSync(
            join(f.resources, "espeak-ng/SOURCE.txt"),
            "Source: https://github.com/fazer-ai/reader/releases/download/v1.0.0/fazer-ai-reader_1.0.0_x86_64-pc-windows-msvc_gpl-sources.tar\n",
          ),
      ],
    ];
    for (const [name, breakIt] of cases) {
      const f = fakeInstaller();
      breakIt(f);
      await expect(
        verifyResources(f.resources, { ...withData(f), sources: f.sources }),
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

  test("the checksum manifest is read with LF or CRLF line endings", () => {
    const line = `${"a".repeat(64)}  cmn_dict`;
    expect(parseSums(`${line}\n`)).toEqual([["a".repeat(64), "cmn_dict"]]);
    expect(parseSums(`${line}\r\n${line}\r\n`)).toEqual([
      ["a".repeat(64), "cmn_dict"],
      ["a".repeat(64), "cmn_dict"],
    ]);
  });

  test("the eSpeak NG data tree is checked out byte for byte on every OS", () => {
    for (const path of [
      "src-tauri/resources/espeak-ng-data/pt_dict",
      "src-tauri/resources/espeak-ng-data/lang/roa/pt-BR",
      "licenses/espeak-ng-data/SHA256SUMS",
    ]) {
      const out = Bun.spawnSync(["git", "check-attr", "text", "--", path], {
        cwd: root,
      }).stdout.toString();
      expect(out.trim()).toBe(`${path}: text: unset`);
    }
  });

  test("an updater .app.tar.gz is unpacked and verified like the .app", async () => {
    const f = fakeInstaller();
    const archive = join(f.dir, "fazer.ai reader.app.tar.gz");
    const made = Bun.spawnSync([
      "tar",
      "-czf",
      archive,
      "-C",
      f.dir,
      "Contents",
    ]);
    expect(made.exitCode).toBe(0);
    const { dir, cleanup } = unpack(archive);
    try {
      const resources = findResources(dir);
      expect(resources).not.toBeNull();
      await verifyResources(resources!, { ...withData(f), sources: f.sources });
    } finally {
      cleanup();
    }
  });

  test("findResources does not follow symlinks (a DMG links /Applications)", () => {
    const f = fakeInstaller();
    const mount = join(f.dir, "mount");
    mkdirSync(mount);
    symlinkSync(f.resources, join(mount, "Applications"));
    expect(findResources(mount)).toBeNull();
  });
});

describe("verify-bundle CLI arguments", () => {
  test("one or many installers, with or without --sources", () => {
    expect(parseArgs(["a.deb"])).toEqual({ artifacts: ["a.deb"] });
    expect(parseArgs(["a.deb", "b.rpm"])).toEqual({
      artifacts: ["a.deb", "b.rpm"],
    });
    expect(parseArgs(["a.deb", "--sources", "s.tar", "b.rpm"])).toEqual({
      artifacts: ["a.deb", "b.rpm"],
      sources: "s.tar",
    });
    expect(
      parseArgs([
        "--appimage-sources",
        "x.tar",
        "a.AppImage",
        "--sources",
        "s.tar",
      ]),
    ).toEqual({
      artifacts: ["a.AppImage"],
      sources: "s.tar",
      appimageSources: "x.tar",
    });
    expect(parseArgs(["a.deb", "--notices", "n.txt"])).toEqual({
      artifacts: ["a.deb"],
      notices: "n.txt",
    });
  });

  test("a flag without a value, or no installer, fails", () => {
    expect(() => parseArgs(["a.deb", "--sources"])).toThrow(VerifyError);
    expect(() => parseArgs(["--sources", "--appimage-sources", "x"])).toThrow(
      VerifyError,
    );
    expect(() => parseArgs(["--sources", "s.tar"])).toThrow(VerifyError);
    expect(() => parseArgs([])).toThrow(VerifyError);
  });

  test("the CLI verifies a single installer given without --sources", () => {
    const f = fakeInstaller();
    const result = Bun.spawnSync(
      ["bun", join(root, "scripts/release/verify-bundle.ts"), f.dir],
      { stderr: "pipe", env: { ...process.env, VERIFY_BUNDLE_OFFLINE: "1" } },
    );
    // Without --sources the source URLs must answer, which the offline
    // switch refuses: the CLI got as far as checking the installer.
    expect(result.stderr.toString()).toContain("does not answer");
    expect(result.stderr.toString()).not.toContain("usage");
  });

  test("the CLI fails on an AppImage without --appimage-sources", () => {
    const result = Bun.spawnSync(
      [
        "bun",
        join(root, "scripts/release/verify-bundle.ts"),
        "x.AppImage",
        "--sources",
        "s.tar",
      ],
      { stderr: "pipe" },
    );
    expect(result.exitCode).not.toBe(0);
    expect(result.stderr.toString()).toContain("--appimage-sources");
  });
});

// GNU tar (the one in Git Bash, first on PATH on the Windows runners) reads
// "D:\\..." in -f as a remote host and mangles "-C C:\\..." when Bun calls it.
describe("tarExtract", () => {
  test("Windows uses the system bsdtar with native paths", () => {
    expect(
      tarExtract(
        "D:\\a\\_temp\\gpl\\sources.tar",
        "C:\\Temp\\out",
        false,
        "win32",
        "C:\\Windows",
      ),
    ).toEqual([
      "C:\\Windows\\System32\\tar.exe",
      "-xf",
      "D:\\a\\_temp\\gpl\\sources.tar",
      "-C",
      "C:\\Temp\\out",
    ]);
  });

  test("elsewhere it is tar from PATH, -xzf for gzip", () => {
    expect(tarExtract("/tmp/x/app.tar.gz", "/tmp/out", true, "linux")).toEqual([
      "tar",
      "-xzf",
      "/tmp/x/app.tar.gz",
      "-C",
      "/tmp/out",
    ]);
  });
});

describe("macOS signature", () => {
  test("the .app, the .dmg and the updater archive are checked", () => {
    expect(isMacArtifact("bundle/macos/fazer.ai reader.app")).toBe(true);
    expect(isMacArtifact("bundle/macos/fazer.ai reader.app/")).toBe(true);
    expect(isMacArtifact("bundle/dmg/fazer.ai reader_0.1.3_aarch64.dmg")).toBe(
      true,
    );
    expect(isMacArtifact("bundle/macos/fazer.ai reader.app.tar.gz")).toBe(true);
    expect(isMacArtifact("fazer.ai.reader_0.1.3_amd64.AppImage")).toBe(false);
    expect(isMacArtifact("fazer.ai.reader_0.1.3_x64-setup.exe")).toBe(false);
  });

  test("finds the one .app at the root of a .dmg or an archive", () => {
    const dir = mkdtempSync(join(tmpdir(), "verify-app-"));
    dirs.push(dir);
    mkdirSync(join(dir, "fazer.ai reader.app", "Contents"), {
      recursive: true,
    });
    symlinkSync("/Applications", join(dir, "Applications"));
    expect(findApp(dir)).toBe(join(dir, "fazer.ai reader.app"));
    const app = join(dir, "fazer.ai reader.app");
    expect(findApp(app)).toBe(app);
    mkdirSync(join(dir, "other.app"));
    expect(findApp(dir)).toBeNull();
  });

  // The updater strips the first path component of every member, so a
  // second root would land inside the installed app, outside its seal.
  test("the updater archive holds the .app and nothing else", () => {
    const dir = mkdtempSync(join(tmpdir(), "verify-app-"));
    dirs.push(dir);
    const staging = join(dir, "staging");
    mkdirSync(join(staging, "fazer.ai reader.app", "Contents"), {
      recursive: true,
    });
    const archive = join(dir, "fazer.ai reader.app.tar.gz");
    const pack = (...members: string[]) =>
      expect(
        Bun.spawnSync(["tar", "-czf", archive, "-C", staging, ...members])
          .exitCode,
      ).toBe(0);
    pack("fazer.ai reader.app");
    const one = unpack(archive);
    dirs.push(one.dir);
    expect(macApp(archive, one.dir)).toBe(join(one.dir, "fazer.ai reader.app"));
    mkdirSync(join(staging, "extra", "Contents", "Resources"), {
      recursive: true,
    });
    pack("fazer.ai reader.app", "extra");
    const two = unpack(archive);
    dirs.push(two.dir);
    expect(() => macApp(archive, two.dir)).toThrow(/must hold only the .app/);
    // A .dmg links /Applications next to the app.
    symlinkSync("/Applications", join(staging, "Applications"));
    expect(macApp("fazer.ai reader.dmg", staging)).toBe(
      join(staging, "fazer.ai reader.app"),
    );
  });

  test("updater archive members are named the way the updater reads them", () => {
    const dir = mkdtempSync(join(tmpdir(), "verify-tar-"));
    dirs.push(dir);
    const staging = join(dir, "staging");
    mkdirSync(join(staging, "Reader.app", "Contents"), { recursive: true });
    writeFileSync(join(staging, "Reader.app", "Contents", "Info.plist"), "x");
    const good = join(dir, "good.app.tar.gz");
    const dotted = join(dir, "dotted.app.tar.gz");
    for (const [out, member] of [
      [good, "Reader.app"],
      [dotted, "./Reader.app"],
    ]) {
      const r = Bun.spawnSync(["tar", "-czf", out, "-C", staging, member]);
      expect(r.exitCode).toBe(0);
    }
    expect(() => checkUpdaterMembers(good, "Reader.app")).not.toThrow();
    expect(() => checkUpdaterMembers(dotted, "Reader.app")).toThrow(
      /members outside Reader.app/,
    );
  });

  // The updater (flate2's GzDecoder) reads only the first gzip member, and
  // tar reads them all: an archive with a second member would pass the
  // check and install an incomplete app.
  test("the updater archive is a single gzip member", () => {
    const dir = mkdtempSync(join(tmpdir(), "verify-gz-"));
    dirs.push(dir);
    const staging = join(dir, "staging");
    mkdirSync(join(staging, "Reader.app", "Contents"), { recursive: true });
    writeFileSync(join(staging, "Reader.app", "Contents", "Info.plist"), "x");
    const single = join(dir, "single.app.tar.gz");
    expect(
      Bun.spawnSync(["tar", "-czf", single, "-C", staging, "Reader.app"])
        .exitCode,
    ).toBe(0);
    expect(() => checkSingleGzipMember(single)).not.toThrow();

    // The tar stream split before Info.plist, each half its own member:
    // tar recovers the file, the updater would install an app without it.
    const tarball = Bun.spawnSync([
      "tar",
      "-cf",
      "-",
      "-C",
      staging,
      "Reader.app",
    ]).stdout;
    const at = tarball.indexOf(Buffer.from("Reader.app/Contents/Info.plist"));
    expect(at % 512).toBe(0);
    const twice = join(dir, "twice.app.tar.gz");
    writeFileSync(
      twice,
      Buffer.concat([
        Bun.gzipSync(tarball.subarray(0, at)),
        Bun.gzipSync(tarball.subarray(at)),
      ]),
    );
    const staged = unpack(twice);
    dirs.push(staged.dir);
    expect(
      readFileSync(
        join(staged.dir, "Reader.app", "Contents", "Info.plist"),
        "utf8",
      ),
    ).toBe("x");
    expect(() => checkSingleGzipMember(twice)).toThrow(/single gzip member/);
    expect(() => macApp(twice, staged.dir)).toThrow(/single gzip member/);

    const bytes = readFileSync(single);
    const trailing = join(dir, "trailing.app.tar.gz");
    writeFileSync(trailing, Buffer.concat([bytes, Buffer.from("junk")]));
    expect(() => checkSingleGzipMember(trailing)).toThrow(/single gzip member/);

    // A wrong CRC-32 in the trailer: the updater's decoder refuses it.
    const badCrc = Buffer.from(bytes);
    badCrc[badCrc.length - 8] ^= 0xff;
    const crc = join(dir, "crc.app.tar.gz");
    writeFileSync(crc, badCrc);
    expect(() => checkSingleGzipMember(crc)).toThrow(/single gzip member/);

    const cut = join(dir, "cut.app.tar.gz");
    writeFileSync(cut, bytes.subarray(0, bytes.length - 12));
    expect(() => checkSingleGzipMember(cut)).toThrow();
  });

  // codesign's answer for the 0.1.2 bundle: only the linker's signature on
  // the executable, nothing sealing the bundle.
  test("a bundle the signature does not seal is refused", () => {
    const calls: string[][] = [];
    expect(() =>
      checkMacSignature("x/fazer.ai reader.app", (cmd) => {
        calls.push(cmd);
        return {
          exitCode: 1,
          stderr:
            "x/fazer.ai reader.app: code has no resources but signature indicates they must be present\n",
        };
      }),
    ).toThrow(/code has no resources but signature indicates/);
    expect(calls).toEqual([
      ["codesign", "--verify", "--deep", "--strict", "x/fazer.ai reader.app"],
    ]);
    expect(() =>
      checkMacSignature("x/fazer.ai reader.app", () => ({
        exitCode: 0,
        stderr: "",
      })),
    ).not.toThrow();
  });
});

describe("libraries loaded through @rpath", () => {
  const otool = [
    "x/fazer-ai-reader:",
    "\t@rpath/libonnxruntime.1.23.2.dylib (compatibility version 0.0.0, current version 1.23.2)",
    "\t/System/Library/Frameworks/AppKit.framework/Versions/C/AppKit (compatibility version 45.0.0)",
    "\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)",
  ].join("\n");

  test("reads the @rpath libraries from otool -L", () => {
    expect(rpathLibraries(otool)).toEqual(["libonnxruntime.1.23.2.dylib"]);
    expect(rpathLibraries("x:\n\t/usr/lib/libSystem.B.dylib (x)")).toEqual([]);
  });

  const loadCommands = (rpath: string | null) =>
    [
      "Load command 12",
      "      cmd LC_BUILD_VERSION",
      "  cmdsize 32",
      " platform 1",
      "    minos 13.4",
      "      sdk 15.5",
      ...(rpath
        ? [
            "Load command 30",
            "          cmd LC_RPATH",
            "      cmdsize 48",
            `         path ${rpath} (offset 12)`,
          ]
        : []),
    ].join("\n");

  test("reads the run paths from otool -l", () => {
    expect(rpaths(loadCommands("@executable_path/../Frameworks"))).toEqual([
      "@executable_path/../Frameworks",
    ]);
    expect(rpaths(loadCommands(null))).toEqual([]);
  });

  // The Intel build links ONNX Runtime dynamically: dyld looks for it in the
  // executable's run paths, and the app stops at launch when it is not there.
  test("each one must be found through the executable's run paths", () => {
    const app = mkdtempSync(join(tmpdir(), "verify-rpath-"));
    dirs.push(app);
    mkdirSync(join(app, "Contents", "MacOS"), { recursive: true });
    writeFileSync(join(app, "Contents", "MacOS", "fazer-ai-reader"), "");
    let rpath: string | null = "@executable_path/../Frameworks";
    let libArch = "x86_64";
    const tools = {
      libraries: () => otool,
      loadCommands: () => loadCommands(rpath),
      archs: (file: string) => (file.endsWith(".dylib") ? libArch : "x86_64"),
    };
    expect(() => checkRpathLibraries(app, tools)).toThrow(
      "fazer-ai-reader loads @rpath/libonnxruntime.1.23.2.dylib, which none of its run paths (@executable_path/../Frameworks) holds",
    );
    mkdirSync(join(app, "Contents", "Frameworks"));
    writeFileSync(
      join(app, "Contents", "Frameworks", "libonnxruntime.1.23.2.dylib"),
      "",
    );
    expect(() => checkRpathLibraries(app, tools)).not.toThrow();
    // An Apple Silicon library in the Intel app does not load.
    libArch = "arm64";
    expect(() => checkRpathLibraries(app, tools)).toThrow(
      "libonnxruntime.1.23.2.dylib is arm64, but fazer-ai-reader is x86_64",
    );
    libArch = "x86_64";
    // The library is there, but the executable has no run path to it.
    rpath = null;
    expect(() => checkRpathLibraries(app, tools)).toThrow(
      /none of its run paths \(none\)/,
    );
  });
});

describe("minimum macOS", () => {
  const commands = (minos: string) =>
    `Load command 9\n      cmd LC_BUILD_VERSION\n  cmdsize 32\n platform 1\n    minos ${minos}\n      sdk 26.5\n`;

  test("reads a Mach-O's minimum macOS from otool -l", () => {
    expect(machoMinos(commands("26.0"))).toBe("26.0");
    // Older binaries carry LC_VERSION_MIN_MACOSX instead.
    expect(
      machoMinos(
        "      cmd LC_VERSION_MIN_MACOSX\n  cmdsize 16\n  version 10.13\n      sdk 11.0\n",
      ),
    ).toBe("10.13");
    expect(machoMinos("no load commands")).toBeNull();
    // A universal binary: the newest slice counts.
    expect(machoMinos(commands("13.0") + commands("26.0"))).toBe("26.0");
    expect(compareMacos("13.0", "13")).toBe(0);
    expect(compareMacos("13.4", "26.0")).toBeLessThan(0);
    expect(compareMacos("10.13", "10.9")).toBeGreaterThan(0);
  });

  // 0.1.3 promised macOS 10.13 and shipped an espeak-ng built for macOS 26
  // (Homebrew's arm64_tahoe bottle): it does not run on any older macOS.
  test("no binary in the app needs a newer macOS than the app promises", () => {
    const app = mkdtempSync(join(tmpdir(), "verify-minos-"));
    dirs.push(app);
    const espeak = join(app, "Contents", "Resources", "resources", "espeak-ng");
    mkdirSync(espeak, { recursive: true });
    mkdirSync(join(app, "Contents", "MacOS"), { recursive: true });
    // Mach-O 64-bit magic, then anything.
    const macho = new Uint8Array([0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0]);
    writeFileSync(join(app, "Contents", "MacOS", "fazer-ai-reader"), macho);
    writeFileSync(join(espeak, "espeak-ng"), macho);
    writeFileSync(join(espeak, "phontab"), "not a binary");
    const minos: Record<string, string> = {
      "fazer-ai-reader": "11.0",
      "espeak-ng": "26.0",
    };
    const tools = {
      minimum: () => "10.13",
      loadCommands: (file: string) =>
        commands(minos[file.split("/").pop()!] ?? "1.0"),
    };
    expect(() => checkMinimumMacos(app, tools)).toThrow(
      "fazer-ai-reader needs macOS 11.0, espeak-ng needs macOS 26.0, the app promises 10.13 (LSMinimumSystemVersion)",
    );
    minos["espeak-ng"] = "10.9";
    expect(() => checkMinimumMacos(app, tools)).toThrow(
      "fazer-ai-reader needs macOS 11.0, the app promises 10.13 (LSMinimumSystemVersion)",
    );
    tools.minimum = () => "13.0";
    expect(() => checkMinimumMacos(app, tools)).not.toThrow();
  });
});
