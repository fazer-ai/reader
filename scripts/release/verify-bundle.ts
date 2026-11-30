// Checks a built installer before it is published: the notices are in it,
// every bundled GPL component has resolvable source for its exact package,
// the eSpeak NG data matches its recorded provenance, and the packaged
// eSpeak NG runs.
//
// usage: bun scripts/release/verify-bundle.ts <artifact>... [--sources <asset>]
//          [--appimage-sources <asset>]
//   <artifact>  a .app directory, a .dmg, the updater .app.tar.gz, a .deb,
//               an .rpm, an .AppImage, a Windows NSIS .exe or .msi, or a
//               directory that holds the app's resources
//   --sources   the gpl-sources release asset of the same build (a .tar, or
//               the directory it was packed from). SOURCE.txt in every
//               installer must point at it. Without it, each source URL
//               must answer instead.
//   --appimage-sources  the appimage-sources release asset of the same
//               build, required when an .AppImage is verified
//   --notices   the THIRD-PARTY-NOTICES.txt the build generated: every
//               installer must carry an identical copy

import { createHash } from "node:crypto";
import {
  existsSync,
  lstatSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  statSync,
} from "node:fs";
import { tmpdir } from "node:os";
import * as nodePath from "node:path";
import { basename, join, resolve } from "node:path";
import { checkAppImage } from "../ci/gpl/appimage";
import {
  checkCoverage,
  espeakDataSource,
  licenseFiles,
  type DataSource,
  type Provenance,
} from "../ci/gpl/lib";

const root = resolve(import.meta.dir, "../..");

export class VerifyError extends Error {}

function check(ok: boolean, message: string) {
  if (!ok) throw new VerifyError(message);
}

/** Directory holding espeak-ng-data inside an unpacked artifact. Symlinks
 *  are not followed (a DMG links /Applications). */
export function findResources(dir: string, depth = 0): string | null {
  if (depth > 8 || !existsSync(dir) || !lstatSync(dir).isDirectory())
    return null;
  const entries = readdirSync(dir);
  if (entries.includes("espeak-ng-data") && entries.includes("espeak-ng"))
    return dir;
  for (const entry of entries) {
    const found = findResources(join(dir, entry), depth + 1);
    if (found) return found;
  }
  return null;
}

function spawn(cmd: string[], cwd?: string) {
  const result = Bun.spawnSync(cmd, { cwd, stderr: "pipe" });
  check(
    result.exitCode === 0,
    `${cmd.join(" ")} failed: ${result.stderr.toString()}`,
  );
}

/** Whether `artifact` is a macOS bundle or carries one. */
export function isMacArtifact(artifact: string): boolean {
  return /\.(app|dmg|app\.tar\.gz)\/?$/.test(artifact);
}

/** The .app in an unpacked macOS artifact: `dir` itself, or a .app directly
 *  in it (the root of a .dmg or of the updater archive). */
export function findApp(dir: string): string | null {
  if (dir.replace(/\/+$/, "").endsWith(".app")) return dir;
  const apps = readdirSync(dir).filter(
    (entry) =>
      entry.endsWith(".app") && lstatSync(join(dir, entry)).isDirectory(),
  );
  return apps.length === 1 ? join(dir, apps[0]) : null;
}

/** The .app in an unpacked macOS artifact. The updater installs every
 *  member of its archive under the app (it strips the first path
 *  component), so that archive must hold the .app and nothing else. */
export function macApp(artifact: string, dir: string): string {
  const app = findApp(dir);
  if (!app) throw new VerifyError(`no single .app found in ${artifact}`);
  if (artifact.endsWith(".app.tar.gz")) {
    const roots = readdirSync(dir);
    check(
      roots.length === 1,
      `${artifact} holds ${roots.join(", ")}: the updater archive must hold only the .app`,
    );
    checkUpdaterMembers(artifact, basename(app));
  }
  return app;
}

/** Every member of the updater archive is the .app or under it, named as
 *  the updater reads it: it drops the first path component, so a member
 *  named `./x.app/Contents` would install `x.app/Contents` inside the app. */
export function checkUpdaterMembers(archive: string, appName: string) {
  const listed = Bun.spawnSync(["tar", "-tzf", resolve(archive)], {
    stderr: "pipe",
    stdout: "pipe",
  });
  check(
    listed.exitCode === 0,
    `tar -tzf ${archive} failed: ${listed.stderr.toString()}`,
  );
  const members = listed.stdout.toString().split("\n").filter(Boolean);
  const stray = members.filter(
    (m) => m !== appName && m !== `${appName}/` && !m.startsWith(`${appName}/`),
  );
  check(
    members.length > 0 && stray.length === 0,
    `${archive} has members outside ${appName}/: ${stray.slice(0, 3).join(", ")}`,
  );
}

export type CodesignRunner = (cmd: string[]) => {
  exitCode: number;
  stderr: string;
};

const runCodesign: CodesignRunner = (cmd) => {
  const result = Bun.spawnSync(cmd, { stderr: "pipe", stdout: "pipe" });
  return { exitCode: result.exitCode ?? 1, stderr: result.stderr.toString() };
};

/** The .app's signature is valid and seals the whole bundle, nested code
 *  included. */
export function checkMacSignature(
  app: string,
  run: CodesignRunner = runCodesign,
) {
  const result = run(["codesign", "--verify", "--deep", "--strict", app]);
  check(
    result.exitCode === 0,
    `${app} is not properly signed (codesign --verify --deep --strict): ${result.stderr.trim()}`,
  );
}

/** Libraries the app's executables load through @rpath, from `otool -L`. */
export function rpathLibraries(otoolOutput: string): string[] {
  return otoolOutput
    .split("\n")
    .map((line) => line.trim().match(/^@rpath\/(\S+)/)?.[1])
    .filter((name): name is string => !!name);
}

/** Every library the executables load through @rpath (the Intel build's
 *  ONNX Runtime) ships in Contents/Frameworks, where the app's rpath points:
 *  a missing one stops the app at launch. */
export function checkRpathLibraries(
  app: string,
  otool: (file: string) => string = (file) => {
    const result = Bun.spawnSync(["otool", "-L", file], { stdout: "pipe" });
    check(result.exitCode === 0, `otool -L ${file} failed`);
    return result.stdout.toString();
  },
) {
  const macos = join(app, "Contents", "MacOS");
  for (const exe of readdirSync(macos)) {
    for (const lib of rpathLibraries(otool(join(macos, exe)))) {
      check(
        existsSync(join(app, "Contents", "Frameworks", lib)),
        `${exe} loads @rpath/${lib}, which is not in Contents/Frameworks`,
      );
    }
  }
}

/** The tar command that extracts `archive` into `out`. On Windows it is the
 *  system bsdtar: the GNU tar that Git Bash puts first on PATH reads a drive
 *  letter as a remote host in `-f D:\\...` and mangles `-C C:\\...` when a
 *  native process calls it. */
export function tarExtract(
  archive: string,
  out: string,
  gzip: boolean,
  platform: NodeJS.Platform = process.platform,
  systemRoot: string = process.env.SystemRoot ?? "C:\\Windows",
): string[] {
  const tar =
    platform === "win32"
      ? nodePath.win32.join(systemRoot, "System32", "tar.exe")
      : "tar";
  return [tar, gzip ? "-xzf" : "-xf", archive, "-C", out];
}

/** Unpacks an installer the way a recipient would get its files. */
export function unpack(artifact: string): {
  dir: string;
  cleanup: () => void;
} {
  const none = () => {};
  if (statSync(artifact).isDirectory()) return { dir: artifact, cleanup: none };
  const out = mkdtempSync(join(tmpdir(), "verify-bundle-"));
  const path = resolve(artifact);
  if (path.endsWith(".deb")) spawn(["dpkg-deb", "-x", path, out]);
  else if (path.endsWith(".rpm")) spawn(["bsdtar", "-xf", path, "-C", out]);
  else if (path.endsWith(".tar") || path.endsWith(".tar.gz")) {
    spawn(tarExtract(path, out, path.endsWith(".tar.gz")));
  } else if (path.endsWith(".AppImage")) {
    spawn(["chmod", "+x", path]);
    spawn([path, "--appimage-extract"], out);
  } else if (path.endsWith(".dmg")) {
    spawn([
      "hdiutil",
      "attach",
      "-nobrowse",
      "-readonly",
      "-mountpoint",
      out,
      path,
    ]);
    return {
      dir: out,
      cleanup: () => spawn(["hdiutil", "detach", out, "-force"]),
    };
  } else if (path.endsWith(".msi")) {
    // An administrative install extracts the files under their real names
    // (7z would give the MSI's internal file keys).
    spawn(["msiexec", "/a", path, "/qn", `TARGETDIR=${out}`]);
  } else spawn(["7z", "x", "-y", `-o${out}`, path]);
  return { dir: out, cleanup: none };
}

/** A release asset given as its .tar or as the directory it was packed
 *  from, unpacked, with the asset's file name. */
export function openAsset(path: string): { dir: string; asset: string } {
  const asset = basename(path);
  return { dir: unpack(path).dir, asset };
}

/** SHA256SUMS lines ("<sha256>  <file>"), LF or CRLF. */
export function parseSums(text: string): Array<[string, string]> {
  return text
    .split(/\r?\n/)
    .filter((line) => line.trim().length > 0)
    .map((line) => [line.slice(0, 64), line.slice(66)]);
}

function digestOf(path: string, algo: string): string {
  return createHash(algo).update(readFileSync(path)).digest("hex");
}

export interface VerifyOptions {
  /** The THIRD-PARTY-NOTICES.txt the build generated: the installed copy
   *  must be identical. */
  notices?: string;
  /** The unpacked gpl-sources asset. */
  sources?: string;
  /** Its asset name, when `sources` is not named after it. */
  sourcesAsset?: string;
  /** The pinned eSpeak NG data source (overridable in tests). */
  dataSource?: DataSource;
  /** Checks a source URL answers (overridable in tests). */
  resolvable?: (url: string) => Promise<boolean>;
  /** Runs the packaged eSpeak NG (overridable in tests). */
  run?: (
    cmd: string[],
    env: Record<string, string>,
  ) => { code: number; out: string };
}

async function urlAnswers(url: string): Promise<boolean> {
  const response = await fetch(url, { method: "HEAD", redirect: "follow" });
  return response.ok;
}

function runCommand(cmd: string[], env: Record<string, string>) {
  const result = Bun.spawnSync(cmd, {
    env: { ...process.env, ...env },
    stderr: "pipe",
  });
  return { code: result.exitCode ?? 1, out: result.stdout.toString() };
}

export async function verifyResources(
  resources: string,
  options: VerifyOptions = {},
) {
  const notices = join(resources, "THIRD-PARTY-NOTICES.txt");
  check(existsSync(notices), "THIRD-PARTY-NOTICES.txt is missing");
  const text = readFileSync(notices, "utf8");
  for (const needle of [
    "ONNX Runtime",
    "MPL-2.0 crates",
    "eSpeak NG data",
    "Rust crates",
  ]) {
    check(
      text.includes(needle),
      `THIRD-PARTY-NOTICES.txt has no ${needle} section`,
    );
  }
  // The app's own MIT notice (Parrot and Handy) is in it, in full.
  check(
    text.includes(readFileSync(join(root, "LICENSE"), "utf8")),
    "THIRD-PARTY-NOTICES.txt does not carry the app's LICENSE in full",
  );
  if (options.notices) {
    check(
      text === readFileSync(options.notices, "utf8"),
      `THIRD-PARTY-NOTICES.txt differs from the generated ${options.notices}`,
    );
  }

  // The eSpeak NG data is exactly what licenses/espeak-ng-data records.
  const data = join(resources, "espeak-ng-data");
  const sums = parseSums(
    readFileSync(join(root, "licenses/espeak-ng-data/SHA256SUMS"), "utf8"),
  );
  for (const [sum, file] of sums) {
    const path = join(data, file);
    check(existsSync(path), `espeak-ng-data/${file} is missing`);
    check(
      digestOf(path, "sha256") === sum,
      `espeak-ng-data/${file} differs from its provenance`,
    );
  }

  const espeak = join(resources, "espeak-ng");
  for (const file of ["COPYING", "SOURCE.txt", "PROVENANCE.json"]) {
    check(existsSync(join(espeak, file)), `espeak-ng/${file} is missing`);
  }
  const provenance: Provenance = JSON.parse(
    readFileSync(join(espeak, "PROVENANCE.json"), "utf8"),
  );
  checkCoverage(readdirSync(espeak), provenance);
  // Every license text that applies, byte for byte the one in licenses/.
  for (const [from, to] of licenseFiles(provenance)) {
    const path = join(espeak, to);
    check(existsSync(path), `espeak-ng/${to} is missing`);
    check(
      readFileSync(path).equals(readFileSync(join(root, "licenses", from))),
      `espeak-ng/${to} differs from licenses/${from}`,
    );
  }

  // Every source archive, the data's included, is in this build's release
  // asset, which SOURCE.txt points at. Without the asset, each URL answers.
  const resolvable = options.resolvable ?? urlAnswers;
  const wanted = [
    ...provenance.components.flatMap((c) => c.sources),
    options.dataSource ?? espeakDataSource(),
  ];
  if (options.sources) {
    const asset = options.sourcesAsset ?? basename(options.sources);
    const sourceText = readFileSync(join(espeak, "SOURCE.txt"), "utf8");
    check(
      sourceText.includes(`/${asset}`),
      `espeak-ng/SOURCE.txt does not point at the release asset ${asset}`,
    );
    for (const source of wanted) {
      const path = join(options.sources, source.file);
      check(existsSync(path), `${asset} has no ${source.file}`);
      const [algo, expected] = source.digest.split(":");
      check(
        digestOf(path, algo) === expected,
        `${asset}/${source.file} has the wrong ${algo}`,
      );
    }
  } else {
    for (const source of wanted) {
      check(await resolvable(source.url), `${source.url} does not answer`);
    }
  }

  // The packaged eSpeak NG runs and turns pt-BR text into phonemes.
  const binary = ["espeak-ng", "espeak-ng.exe"]
    .map((b) => join(espeak, b))
    .find(existsSync);
  check(!!binary, "the packaged espeak-ng is missing");
  const run = options.run ?? runCommand;
  const result = run(
    [
      binary!,
      `--path=${resources}`,
      "-q",
      "-x",
      "-v",
      "pt-br",
      "teste de leitura",
    ],
    {
      LD_LIBRARY_PATH: espeak,
    },
  );
  check(
    result.code === 0 && result.out.trim().length > 0,
    "the packaged espeak-ng did not run",
  );
}

export interface Args {
  artifacts: string[];
  sources?: string;
  appimageSources?: string;
  notices?: string;
}

const VALUE_FLAGS = {
  "--sources": "sources",
  "--appimage-sources": "appimageSources",
  "--notices": "notices",
} as const;

const USAGE =
  "usage: verify-bundle.ts <artifact>... [--sources <asset>] [--appimage-sources <asset>] [--notices <generated file>]";

export function parseArgs(argv: string[]): Args {
  const args: Args = { artifacts: [] };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg in VALUE_FLAGS) {
      const value = argv[i + 1];
      if (value === undefined || value.startsWith("--")) {
        throw new VerifyError(`${arg} needs a value. ${USAGE}`);
      }
      args[VALUE_FLAGS[arg as keyof typeof VALUE_FLAGS]] = value;
      i++;
    } else if (arg.startsWith("--")) {
      throw new VerifyError(`unknown option ${arg}. ${USAGE}`);
    } else {
      args.artifacts.push(arg);
    }
  }
  if (args.artifacts.length === 0) throw new VerifyError(USAGE);
  return args;
}

if (import.meta.main) {
  const args = parseArgs(process.argv.slice(2));
  if (
    args.artifacts.some((a) => a.endsWith(".AppImage")) &&
    !args.appimageSources
  ) {
    throw new VerifyError(
      "an .AppImage needs --appimage-sources <asset> (its libraries' sources)",
    );
  }
  const sources = args.sources ? openAsset(args.sources) : undefined;
  const appimageSources = args.appimageSources
    ? openAsset(args.appimageSources)
    : undefined;
  const offline = process.env.VERIFY_BUNDLE_OFFLINE === "1";
  for (const artifact of args.artifacts) {
    const { dir, cleanup } = unpack(artifact);
    let failed = false;
    try {
      // On macOS, the signature is checked on the .app the person gets, and
      // the resources are read from that same .app.
      let root = dir;
      if (isMacArtifact(artifact)) {
        const app = macApp(artifact, dir);
        checkMacSignature(app);
        checkRpathLibraries(app);
        root = app;
      }
      const resources = findResources(root);
      if (!resources)
        throw new VerifyError(`no app resources found in ${artifact}`);
      await verifyResources(resources, {
        notices: args.notices,
        sources: sources?.dir,
        sourcesAsset: sources?.asset,
        ...(offline ? { resolvable: async () => false } : {}),
      });
      if (artifact.endsWith(".AppImage")) {
        checkAppImage(
          join(dir, "squashfs-root"),
          appimageSources!.dir,
          appimageSources!.asset,
        );
      }
    } catch (error) {
      failed = true;
      throw error;
    } finally {
      // A failed detach must not hide why the artifact was refused.
      try {
        cleanup();
      } catch (error) {
        if (!failed) throw error;
        console.error(`cleanup of ${artifact} failed: ${error}`);
      }
    }
    console.log(
      `${artifact}: notices, provenance, sources and espeak-ng verified${isMacArtifact(artifact) ? ", signature sealed" : ""}`,
    );
  }
}
