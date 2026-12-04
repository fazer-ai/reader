// Generates THIRD-PARTY-NOTICES.txt for the installers: the license texts
// of every Rust crate compiled into the app for the target, the ONNX
// Runtime build ort links for it, the npm packages bundled into the UI,
// and the eSpeak NG data, with the MPL-2.0 crates listed with their exact
// version and source link.
//
// Runs as part of `tauri build` (beforeBuildCommand), so CI and local
// builds both ship it. Fails when a shipped crate has no license, or when
// the ONNX Runtime version ort links has no notices in licenses/.
//
// usage: bun scripts/licenses/third-party-notices.ts [--target <triple>] [--out <file>]

import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const root = resolve(import.meta.dir, "../..");
const LICENSE_FILE =
  /^(licen[cs]e|copying|notice|copyright|unlicense|authors)([-._].*)?$/i;

export interface CratePackage {
  id: string;
  name: string;
  version: string;
  license: string | null;
  license_file: string | null;
  repository: string | null;
  source: string | null;
  manifest_path: string;
  targets?: Array<{ kind: string[] }>;
}

interface Metadata {
  packages: CratePackage[];
  resolve: {
    root: string | null;
    nodes: Array<{
      id: string;
      deps: Array<{ pkg: string; dep_kinds: Array<{ kind: string | null }> }>;
    }>;
  };
  workspace_members: string[];
}

/** Packages compiled into the app: the root's normal dependencies, followed
 *  transitively. Build and dev dependencies, and proc-macro crates with
 *  what only they use, run at compile time and do not ship. */
export function shippedCrates(
  metadata: Metadata,
  rootName: string,
): CratePackage[] {
  const byId = new Map(metadata.packages.map((p) => [p.id, p]));
  const nodes = new Map(metadata.resolve.nodes.map((n) => [n.id, n]));
  const start = metadata.packages.find(
    (p) => p.name === rootName && metadata.workspace_members.includes(p.id),
  );
  if (!start) throw new Error(`no workspace package ${rootName}`);
  const seen = new Set<string>([start.id]);
  const queue = [start.id];
  while (queue.length > 0) {
    const id = queue.shift()!;
    for (const dep of nodes.get(id)?.deps ?? []) {
      const normal = dep.dep_kinds.some((k) => k.kind === null);
      const procMacro = byId
        .get(dep.pkg)
        ?.targets?.every((t) => t.kind.includes("proc-macro"));
      if (normal && !procMacro && !seen.has(dep.pkg)) {
        seen.add(dep.pkg);
        queue.push(dep.pkg);
      }
    }
  }
  seen.delete(start.id);
  return [...seen]
    .map((id) => byId.get(id)!)
    .filter(Boolean)
    .sort(
      (a, b) =>
        a.name.localeCompare(b.name) || a.version.localeCompare(b.version),
    );
}

/** License and notice files shipped in a package directory. */
export function licenseTexts(
  dir: string,
  licenseFile?: string | null,
): Array<[string, string]> {
  const names = new Set(
    existsSync(dir) ? readdirSync(dir).filter((n) => LICENSE_FILE.test(n)) : [],
  );
  if (licenseFile) names.add(licenseFile);
  return [...names]
    .sort()
    .filter((n) => existsSync(join(dir, n)))
    .map((n) => [n, readFileSync(join(dir, n), "utf8")]);
}

/** ONNX Runtime version ort-sys links for `target`, from its dist table. */
export function onnxRuntimeVersion(
  distTable: string,
  target: string,
): string | null {
  for (const line of distTable.split("\n")) {
    const [feature, triple, url] = line.split("\t");
    if (feature === "none" && triple === target) {
      return url?.match(/ms@([0-9.]+)/)?.[1] ?? null;
    }
  }
  return null;
}

export type OnnxRuntimeLink =
  | { version: string; linking: "static" }
  | { version: string; linking: "dynamic"; package: string };

/** Targets ort-sys has no prebuilt ONNX Runtime for, whose build links
 *  Microsoft's library from a pinned package instead. */
const DYNAMIC_ONNX_RUNTIME: Record<string, string> = {
  "x86_64-apple-darwin": "../ci/onnxruntime-macos-x64.json",
};

/** The ONNX Runtime the app links for `target`: the prebuilt one ort-sys
 *  links statically, or the pinned library a target without one ships. */
export function onnxRuntimeFor(
  distTable: string,
  target: string,
): OnnxRuntimeLink | null {
  const pinFile = DYNAMIC_ONNX_RUNTIME[target];
  if (pinFile) {
    const pin = JSON.parse(
      readFileSync(join(import.meta.dir, pinFile), "utf8"),
    ) as { version: string };
    return {
      version: pin.version,
      linking: "dynamic",
      package: `Microsoft.ML.OnnxRuntime ${pin.version} from NuGet`,
    };
  }
  const version = onnxRuntimeVersion(distTable, target);
  return version ? { version, linking: "static" } : null;
}

export function isMpl(license: string | null): boolean {
  return !!license && /MPL-2\.0/.test(license) && !/\bOR\b/.test(license);
}

function hostTriple(): string {
  const out = Bun.spawnSync(["rustc", "-vV"]).stdout.toString();
  const host = out.match(/^host: (.+)$/m)?.[1];
  if (!host) throw new Error("could not read the host triple from rustc -vV");
  return host;
}

interface NpmPackage {
  name: string;
  version: string;
  license: string;
  dir: string;
}

/** npm packages bundled into the UI: `dependencies` of package.json,
 *  followed transitively through node_modules. */
export function shippedNpm(projectDir: string): NpmPackage[] {
  const out = new Map<string, NpmPackage>();
  const visit = (name: string, fromDir: string) => {
    let dir = fromDir;
    let found: string | null = null;
    while (true) {
      const candidate = join(dir, "node_modules", name);
      if (existsSync(join(candidate, "package.json"))) {
        found = candidate;
        break;
      }
      const parent = dirname(dir);
      if (parent === dir || !dir.startsWith(projectDir)) break;
      dir = parent;
    }
    if (!found || out.has(found)) return;
    const pkg = JSON.parse(readFileSync(join(found, "package.json"), "utf8"));
    const license =
      typeof pkg.license === "string"
        ? pkg.license
        : (pkg.license?.type ?? "UNKNOWN");
    out.set(found, {
      name: pkg.name ?? name,
      version: pkg.version ?? "",
      license,
      dir: found,
    });
    for (const dep of Object.keys(pkg.dependencies ?? {})) visit(dep, found);
  };
  const manifest = JSON.parse(
    readFileSync(join(projectDir, "package.json"), "utf8"),
  );
  for (const dep of Object.keys(manifest.dependencies ?? {}))
    visit(dep, projectDir);
  return [...out.values()].sort((a, b) => a.name.localeCompare(b.name));
}

function section(title: string): string {
  return `\n${"=".repeat(78)}\n${title}\n${"=".repeat(78)}\n`;
}

/** Notice texts grouped so identical texts appear once. */
function grouped(
  entries: Array<{ label: string; texts: Array<[string, string]> }>,
): string {
  const groups = new Map<string, { text: string; labels: string[] }>();
  for (const { label, texts } of entries) {
    for (const [file, text] of texts) {
      const key = createHash("sha256").update(text.trim()).digest("hex");
      const group = groups.get(key) ?? { text: text.trim(), labels: [] };
      group.labels.push(`${label} (${file})`);
      groups.set(key, group);
    }
  }
  return [...groups.values()]
    .map((g) => `\n--- ${g.labels.join(", ")}\n\n${g.text}\n`)
    .join("");
}

export function generate(target: string): string {
  const metadataRun = Bun.spawnSync(
    [
      "cargo",
      "metadata",
      "--format-version",
      "1",
      "--locked",
      "--filter-platform",
      target,
      "--manifest-path",
      join(root, "src-tauri/Cargo.toml"),
    ],
    { stderr: "pipe" },
  );
  if (metadataRun.exitCode !== 0) {
    throw new Error(`cargo metadata failed: ${metadataRun.stderr.toString()}`);
  }
  const metadata: Metadata = JSON.parse(metadataRun.stdout.toString());
  const crates = shippedCrates(metadata, "fazer-ai-reader");

  const unlicensed = crates.filter(
    (c) =>
      !c.license &&
      licenseTexts(dirname(c.manifest_path), c.license_file).length === 0,
  );
  if (unlicensed.length > 0) {
    throw new Error(
      `no license for ${unlicensed.map((c) => c.name).join(", ")}`,
    );
  }

  const ortSys = crates.find((c) => c.name === "ort-sys");
  let onnx = "";
  if (ortSys) {
    const dist = join(dirname(ortSys.manifest_path), "build/download/dist.txt");
    const linked = onnxRuntimeFor(
      existsSync(dist) ? readFileSync(dist, "utf8") : "",
      target,
    );
    if (!linked)
      throw new Error(`ort-sys links no prebuilt ONNX Runtime for ${target}`);
    const version = linked.version;
    const dir = join(root, "licenses/onnxruntime", version);
    if (!existsSync(join(dir, "LICENSE"))) {
      throw new Error(
        `no notices for ONNX Runtime ${version} in licenses/onnxruntime`,
      );
    }
    onnx =
      section(
        linked.linking === "static"
          ? `ONNX Runtime ${version} (statically linked through ort-sys ${ortSys.version})`
          : `ONNX Runtime ${version} (dynamically linked, ${linked.package}, in Contents/Frameworks)`,
      ) +
      readFileSync(join(dir, "SOURCE.txt"), "utf8") +
      "\n" +
      readFileSync(join(dir, "LICENSE"), "utf8") +
      section(`ONNX Runtime ${version}: third-party notices`) +
      readFileSync(join(dir, "ThirdPartyNotices.txt"), "utf8");
  }

  const mpl = crates.filter((c) => isMpl(c.license));
  const npm = shippedNpm(root);
  const out = [
    "fazer.ai reader: third-party software notices",
    "",
    `Generated for ${target}. The fazer.ai reader source code is under the MIT`,
    "License, reproduced in full below. This file lists the software compiled",
    "or bundled into this build and reproduces its license and notice texts.",
    section("fazer.ai reader, Parrot and Handy (MIT License)"),
    readFileSync(join(root, "LICENSE"), "utf8"),
    "eSpeak NG and pcaudiolib (GPL-3.0-or-later) ship as a separate program in",
    "resources/espeak-ng, with their license texts and exact source in",
    "COPYING, SOURCE.txt and PROVENANCE.json there.",
    section("eSpeak NG data (resources/espeak-ng-data)"),
    readFileSync(join(root, "licenses/espeak-ng-data/SOURCE.txt"), "utf8"),
    "License: GPL-3.0-or-later. Full text below, in the eSpeak NG section.",
    section("Canora Portuguese (Apache-2.0)"),
    readFileSync(join(root, "licenses/canora/SOURCE.txt"), "utf8"),
    readFileSync(join(root, "licenses/canora/NOTICE"), "utf8"),
    "",
    readFileSync(join(root, "licenses/canora/LICENSE"), "utf8"),
    section("MPL-2.0 crates compiled into this build (unmodified)"),
    "The source of each is at the link next to it.",
    "",
    ...mpl.map(
      (c) =>
        `${c.name} ${c.version}: https://static.crates.io/crates/${c.name}/${c.name}-${c.version}.crate`,
    ),
    onnx,
    section(`Rust crates compiled into this build (${crates.length})`),
    ...crates.map((c) => {
      const where = c.source?.startsWith("git+")
        ? c.source
        : c.source
          ? `https://crates.io/crates/${c.name}/${c.version}`
          : "vendored in this repository";
      return `${c.name} ${c.version}  ${c.license ?? "see license file"}  ${where}`;
    }),
    grouped(
      crates.map((c) => ({
        label: `${c.name} ${c.version}`,
        texts: licenseTexts(dirname(c.manifest_path), c.license_file),
      })),
    ),
    section(`npm packages bundled into the interface (${npm.length})`),
    ...npm.map((p) => `${p.name} ${p.version}  ${p.license}`),
    grouped(
      npm.map((p) => ({
        label: `${p.name} ${p.version}`,
        texts: licenseTexts(p.dir),
      })),
    ),
    section("eSpeak NG: GNU General Public License version 3"),
    readFileSync(join(root, "licenses/espeak-ng/COPYING"), "utf8"),
  ];
  return out.join("\n");
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const flag = (name: string) => {
    const i = args.indexOf(name);
    return i >= 0 ? args[i + 1] : undefined;
  };
  const target =
    flag("--target") ?? process.env.TAURI_ENV_TARGET_TRIPLE ?? hostTriple();
  const out =
    flag("--out") ?? join(root, "src-tauri/resources/THIRD-PARTY-NOTICES.txt");
  const text = generate(target);
  writeFileSync(out, text);
  console.log(`${out}: ${text.length} bytes for ${target}`);
}
