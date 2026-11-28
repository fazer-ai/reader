// Provenance of the GPL-3.0 programs bundled with the app (eSpeak NG and
// pcaudiolib): which package each copied file came from, the exact source
// that package was built from, and the license texts that go next to them.
//
// The functions here are pure (or take their command runner as an
// argument) so the unit tests can drive them with fixtures. The CLIs in
// scripts/ci/*.ts wire them to the real package managers.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { basename } from "node:path";

export type Origin = "homebrew" | "debian" | "msi";

export interface SourceFile {
  /** File name of the source archive as attached to a release. */
  file: string;
  url: string;
  /** "sha256:<hex>" or "sha512:<hex>". */
  digest: string;
}

export interface Component {
  /** "eSpeak NG" or "pcaudiolib". */
  name: string;
  license: string;
  /** Files of the bundle (relative to resources/espeak-ng) it provides. */
  files: string[];
  origin: Origin;
  /** Package that installed the files and its exact version. */
  package: string;
  packageVersion: string;
  /** Upstream version the package was built from. */
  upstreamVersion: string;
  /** Where the build recipe lives (formula, source package, release). */
  recipe: string;
  /** Exact source archives, including distro patches when there are any. */
  sources: SourceFile[];
}

export interface Provenance {
  origin: Origin;
  components: Component[];
}

export const LICENSES: Record<string, { name: string; license: string }> = {
  "espeak-ng": { name: "eSpeak NG", license: "GPL-3.0-or-later" },
  pcaudiolib: { name: "pcaudiolib", license: "GPL-3.0-or-later" },
};

/** Component a Homebrew formula or Debian source package is. */
export function componentFor(pkg: string): { name: string; license: string } {
  const known = LICENSES[pkg];
  if (!known) throw new ProvenanceError(`no known license for package ${pkg}`);
  return known;
}

export class ProvenanceError extends Error {}

/** `fail` with a message: provenance that does not close stops packaging. */
function fail(message: string): never {
  throw new ProvenanceError(message);
}

export function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

export type Run = (cmd: string[]) => string;

// ---------------------------------------------------------------- Homebrew

/** Formula and keg version of a file inside a Homebrew Cellar. */
export function kegOf(realPath: string): { formula: string; keg: string } {
  const match = realPath.match(/\/Cellar\/([^/]+)\/([^/]+)\//);
  if (!match) fail(`${realPath} is not inside a Homebrew Cellar`);
  return { formula: match[1], keg: match[2] };
}

interface FormulaJson {
  name: string;
  versions: { stable: string };
  revision: number;
  urls: { stable: { url: string; checksum?: string } };
  tap_git_head?: string;
  ruby_source_path?: string;
  patches?: unknown[];
}

/** Provenance of files copied from Homebrew kegs. `copied` maps each
 *  bundled file name to the real path it was copied from (read before any
 *  install_name_tool rewrite). */
export function homebrewProvenance(
  copied: Record<string, string>,
  formulaJson: (formula: string) => FormulaJson,
): Provenance {
  const byFormula = new Map<string, { keg: string; files: string[] }>();
  for (const [file, realPath] of Object.entries(copied)) {
    const { formula, keg } = kegOf(realPath);
    const entry = byFormula.get(formula) ?? { keg, files: [] };
    if (entry.keg !== keg) {
      fail(`${formula}: files come from two kegs (${entry.keg} and ${keg})`);
    }
    entry.files.push(file);
    byFormula.set(formula, entry);
  }
  const components = [...byFormula.entries()].map(
    ([formula, { keg, files }]) => {
      const info = formulaJson(formula);
      const expected =
        info.revision > 0
          ? `${info.versions.stable}_${info.revision}`
          : info.versions.stable;
      if (keg !== expected) {
        fail(
          `${formula}: the copied keg is ${keg} but the formula describes ${expected}`,
        );
      }
      if (info.patches && info.patches.length > 0) {
        fail(
          `${formula}: the formula applies patches, which are not collected`,
        );
      }
      const checksum = info.urls.stable.checksum;
      if (!checksum) fail(`${formula}: the formula has no source checksum`);
      if (!info.tap_git_head || !info.ruby_source_path) {
        fail(`${formula}: the formula JSON does not say which recipe built it`);
      }
      const url = info.urls.stable.url;
      const { name, license } = componentFor(formula);
      return {
        name,
        license,
        files: files.sort(),
        origin: "homebrew" as const,
        package: formula,
        packageVersion: keg,
        upstreamVersion: info.versions.stable,
        recipe: `https://github.com/Homebrew/homebrew-core/blob/${info.tap_git_head}/${info.ruby_source_path}`,
        sources: [
          {
            file: `${formula}-${info.versions.stable}${archiveExtension(url)}`,
            url,
            digest: `sha256:${checksum}`,
          },
        ],
      };
    },
  );
  return { origin: "homebrew", components };
}

function archiveExtension(url: string): string {
  const match = basename(url).match(/(\.tar\.(gz|xz|bz2|zst)|\.tgz|\.zip)$/);
  return match ? match[1] : ".tar.gz";
}

// ---------------------------------------------------------------- Debian

/** Parses `apt-get source --print-uris` output: one quoted URI per line,
 *  then file name, size and a "SHA256:..." (or other) hash. */
export function parsePrintUris(output: string): SourceFile[] {
  const files: SourceFile[] = [];
  for (const line of output.split("\n")) {
    const match = line.match(/^'([^']+)'\s+(\S+)\s+\d+\s+(\w+):([0-9a-f]+)/i);
    if (!match) continue;
    const algo = match[3].toLowerCase();
    files.push({
      file: match[2],
      url: match[1],
      digest: `${algo}:${match[4]}`,
    });
  }
  return files;
}

/** Provenance of files copied from Debian/Ubuntu packages, asking `dpkg`
 *  which package owns each file and which source package (and exact
 *  version, distro revision included) built it. */
export function debianProvenance(
  copied: Record<string, string>,
  run: Run,
): Provenance {
  const bySource = new Map<string, Component>();
  for (const [file, realPath] of Object.entries(copied)) {
    // With merged /usr a package may register the file under /lib.
    const candidates = [
      realPath,
      realPath.replace(/^\/usr\/lib\//, "/lib/"),
      realPath.replace(/^\/lib\//, "/usr/lib/"),
    ];
    let owner = "";
    for (const candidate of new Set(candidates)) {
      try {
        owner = run(["dpkg", "-S", candidate]).split("\n")[0] ?? "";
        break;
      } catch {
        // try the next spelling of the path
      }
    }
    const pkg = owner.split(":")[0]?.trim();
    if (!pkg) fail(`no Debian package owns ${realPath}`);
    const fields = run([
      "dpkg-query",
      "-W",
      "-f=${source:Package}\t${source:Version}\t${Version}\t${source:Upstream-Version}",
      pkg,
    ]).trim();
    const [source, sourceVersion, version, upstream] = fields.split("\t");
    if (!source || !sourceVersion)
      fail(`${pkg}: dpkg does not know its source`);
    const key = `${source}=${sourceVersion}`;
    const existing = bySource.get(key);
    if (existing) {
      existing.files.push(file);
      continue;
    }
    const uris = parsePrintUris(
      run([
        "apt-get",
        "source",
        "--print-uris",
        "-qq",
        `${source}=${sourceVersion}`,
      ]),
    );
    if (!uris.some((u) => u.file.endsWith(".dsc"))) {
      fail(`${key}: apt-get source found no .dsc (is deb-src enabled?)`);
    }
    const { name, license } = componentFor(source);
    bySource.set(key, {
      name,
      license,
      files: [file],
      origin: "debian",
      package: pkg,
      packageVersion: version,
      upstreamVersion:
        upstream || sourceVersion.replace(/^\d+:/, "").replace(/-[^-]+$/, ""),
      recipe: `https://launchpad.net/ubuntu/+source/${source}/${sourceVersion}`,
      sources: uris,
    });
  }
  for (const c of bySource.values()) c.files.sort();
  return { origin: "debian", components: [...bySource.values()] };
}

// ---------------------------------------------------------------- MSI

export interface MsiPin {
  version: string;
  msiUrl: string;
  msiSha256: string;
  sourceUrl: string;
  sourceSha256: string;
}

/** Provenance of the files copied out of the official eSpeak NG MSI, whose
 *  version and checksums the workflow pins. */
export function msiProvenance(
  files: string[],
  msiPath: string,
  pin: MsiPin,
  hash: (path: string) => string = sha256File,
): Provenance {
  const actual = hash(msiPath);
  if (actual !== pin.msiSha256) {
    fail(`the MSI checksum is ${actual}, the pinned one is ${pin.msiSha256}`);
  }
  if (files.some((f) => /pcaudio/i.test(f))) {
    fail("the eSpeak NG MSI does not ship pcaudiolib");
  }
  return {
    origin: "msi",
    components: [
      {
        name: "eSpeak NG",
        license: "GPL-3.0-or-later",
        files: [...files].sort(),
        origin: "msi",
        package: basename(pin.msiUrl),
        packageVersion: pin.version,
        upstreamVersion: pin.version,
        recipe: `https://github.com/espeak-ng/espeak-ng/releases/tag/${pin.version}`,
        sources: [
          {
            file: `espeak-ng-${pin.version}.tar.gz`,
            url: pin.sourceUrl,
            digest: `sha256:${pin.sourceSha256}`,
          },
        ],
      },
    ],
  };
}

// ---------------------------------------------------------------- checks

/** Every program or library in the bundle directory has provenance. */
export function checkCoverage(bundleFiles: string[], provenance: Provenance) {
  const covered = new Set(provenance.components.flatMap((c) => c.files));
  const binaries = bundleFiles.filter((f) =>
    /^(espeak-ng(\.exe)?|.*\.(dylib|dll)|.*\.so(\.\d+)*)$/i.test(f),
  );
  const missing = binaries.filter((f) => !covered.has(f));
  if (missing.length > 0) {
    fail(`no provenance for ${missing.join(", ")}`);
  }
  for (const c of provenance.components) {
    if (c.sources.length === 0) fail(`${c.name}: no source archive`);
  }
}

// ---------------------------------------------------------------- notices

/** License texts copied next to the binaries, from licenses/. */
export function licenseFiles(provenance: Provenance): Array<[string, string]> {
  const out: Array<[string, string]> = [
    ["espeak-ng/COPYING", "COPYING"],
    ["espeak-ng/COPYING.APACHE", "COPYING.APACHE"],
    ["espeak-ng/COPYING.BSD2", "COPYING.BSD2"],
    ["espeak-ng/COPYING.UCD", "COPYING.UCD"],
  ];
  if (provenance.components.some((c) => c.name === "pcaudiolib")) {
    out.push(["pcaudiolib/COPYING", "COPYING.pcaudiolib"]);
  }
  return out;
}

/** The human-readable SOURCE.txt written next to the binaries. */
export function sourceText(provenance: Provenance): string {
  const lines = [
    "Third-party software bundled in this directory",
    "",
    "fazer.ai reader runs eSpeak NG as a separate program. Its source code is not",
    "modified. The exact source of every file here, including distribution patches",
    "when the build used any, is attached to the fazer.ai reader release this",
    "installer comes from (gpl-sources assets), and is listed below.",
  ];
  if (provenance.origin === "homebrew") {
    lines.push(
      "The only change to the binaries is their library search path",
      "(install_name_tool), so they load the libraries in this directory.",
    );
  }
  if (provenance.origin === "debian") {
    lines.push(
      "The only change to the binary is its library search path",
      "(patchelf --set-rpath '$ORIGIN'), so it loads the libraries in this directory.",
    );
  }
  for (const c of provenance.components) {
    const texts =
      c.name === "pcaudiolib"
        ? "COPYING.pcaudiolib"
        : "COPYING (parts under COPYING.BSD2, COPYING.UCD and COPYING.APACHE)";
    lines.push(
      "",
      `${c.name} ${c.upstreamVersion}`,
      `License: ${c.license}, see ${texts}`,
      `Files: ${c.files.join(", ")}`,
      `Built from: ${c.package} ${c.packageVersion} (${c.origin})`,
      `Recipe: ${c.recipe}`,
      "Source:",
      ...c.sources.map((s) => `  ${s.file} ${s.digest}\n    ${s.url}`),
    );
  }
  return `${lines.join("\n")}\n`;
}
