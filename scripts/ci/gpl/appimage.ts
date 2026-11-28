// Third-party libraries inside the AppImage. Tauri builds the AppImage with
// linuxdeploy, which copies the WebKitGTK, GTK and GStreamer libraries (and
// the GStreamer plugins, since bundleMediaFramework is on) from the build
// machine's Ubuntu packages into the AppDir. Most are LGPL. This module
// names the package, the exact source package and the copyright file of
// each one, writes those notices into the AppDir before it is repacked, and
// lets the verifier check the final AppImage against them.

import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { basename, join, relative, resolve, sep } from "node:path";
import {
  debianComponent,
  ProvenanceError,
  type Component,
  type Provenance,
  type Run,
} from "./lib";

/** Where the notices live inside the AppDir. */
export const NOTICES_DIR = "usr/share/doc/fazer-ai-reader/appimage";

export type RunAll = (cmd: string[]) => { code: number; out: string };

export interface AppImageInventory {
  /** Release asset of this build that holds every source archive. */
  assetUrl: string;
  /** One component per Ubuntu binary package; files are AppDir paths. */
  provenance: Provenance;
}

/** The tools that assemble the AppImage and the license each ships under. */
const TOOLS = [
  {
    name: "linuxdeploy AppRun and its GTK and GStreamer hooks",
    files: "AppRun, AppRun.wrapped, apprun-hooks/",
    license: "MIT",
    texts: ["linuxdeploy-LICENSE.txt", "linuxdeploy-plugin-gtk-LICENSE.txt"],
    url: "https://github.com/linuxdeploy/linuxdeploy",
  },
  {
    name: "AppImage runtime (appimagetool)",
    files: "the runtime at the start of the .AppImage file",
    license: "MIT",
    texts: ["AppImageKit-LICENSE.txt"],
    url: "https://github.com/AppImage/AppImageKit",
  },
];

const fail = (message: string): never => {
  throw new ProvenanceError(message);
};

/** What a file in the AppDir is, by its path relative to the AppDir. */
export function classify(
  rel: string,
  mainBinary: string,
): "own" | "linuxdeploy" | "generated" | "package" {
  if (
    rel === `usr/bin/${mainBinary}` ||
    /^usr\/lib\/[^/]+\/resources\//.test(rel) ||
    rel.startsWith(`${NOTICES_DIR}/`) ||
    /^[^/]+\.(desktop|png|svg)$/.test(rel) ||
    rel === ".DirIcon" ||
    rel.startsWith("usr/share/applications/") ||
    rel.startsWith("usr/share/icons/")
  ) {
    return "own";
  }
  if (
    rel === "AppRun" ||
    rel === "AppRun.wrapped" ||
    rel.startsWith("apprun-hooks/")
  ) {
    return "linuxdeploy";
  }
  if (
    /\.cache$/.test(rel) ||
    /(^|\/)gschemas\.compiled$/.test(rel) ||
    /^usr\/share\/doc\/[^/]+\/copyright$/.test(rel)
  ) {
    return "generated";
  }
  return "package";
}

/** Regular files of the AppDir, relative, with forward slashes. Symlinks
 *  point at files that are listed themselves. */
export function listAppDir(appDir: string): string[] {
  const out: string[] = [];
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir)) {
      const path = join(dir, entry);
      const st = lstatSync(path);
      if (st.isDirectory()) walk(path);
      else if (st.isFile())
        out.push(relative(appDir, path).split(sep).join("/"));
    }
  };
  walk(appDir);
  return out.sort();
}

/** `dpkg -S` lines: "pkg[:arch][, pkg2[:arch]]: /path". */
export function parseDpkgSearch(
  output: string,
): Array<{ packages: string[]; path: string }> {
  const entries: Array<{ packages: string[]; path: string }> = [];
  for (const line of output.split("\n")) {
    const at = line.indexOf(": /");
    if (at <= 0 || line.startsWith("diversion by")) continue;
    const packages = line
      .slice(0, at)
      .split(",")
      .map((p) => p.trim().split(":")[0])
      .filter(Boolean);
    entries.push({ packages, path: line.slice(at + 2).trim() });
  }
  return entries;
}

/** Number of trailing path segments two paths share. */
function sharedTail(a: string, b: string): number {
  const x = a.split("/").reverse();
  const y = b.split("/").reverse();
  let n = 0;
  while (n < x.length && n < y.length && x[n] === y[n]) n++;
  return n;
}

/** Package, exact source and files of every library linuxdeploy copied
 *  into the AppDir. Fails, naming them, when a file no package owns would
 *  ship. */
export function appImageInventory(
  appDir: string,
  options: { mainBinary: string; assetUrl: string },
  runAll: RunAll,
): AppImageInventory {
  const files = listAppDir(appDir).filter(
    (rel) => classify(rel, options.mainBinary) === "package",
  );
  const names = [...new Set(files.map((rel) => basename(rel)))];
  // One dpkg call for every name. It exits 1 when any name has no owner,
  // and still prints the ones it found.
  const found = parseDpkgSearch(
    runAll(["dpkg", "-S", ...names.map((n) => `*/${n}`)]).out,
  );
  const byPackage = new Map<string, string[]>();
  const unowned: string[] = [];
  for (const rel of files) {
    const name = basename(rel);
    const owners = found
      .filter((e) => basename(e.path) === name)
      .sort(
        (a, b) =>
          sharedTail(b.path, rel) - sharedTail(a.path, rel) ||
          a.packages[0].localeCompare(b.packages[0]),
      );
    const pkg = owners[0]?.packages[0];
    if (!pkg) {
      unowned.push(rel);
      continue;
    }
    byPackage.set(pkg, [...(byPackage.get(pkg) ?? []), rel]);
  }
  if (unowned.length > 0) {
    fail(`no Ubuntu package owns ${unowned.join(", ")} in the AppImage`);
  }
  const run: Run = (cmd) => {
    const result = runAll(cmd);
    if (result.code !== 0) fail(`${cmd.join(" ")} failed`);
    return result.out;
  };
  const components: Component[] = [...byPackage.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([pkg, pkgFiles]) =>
      debianComponent(pkg, pkgFiles, run, (source) => ({
        name: source,
        license: `see copyright/${pkg}`,
      })),
    );
  return {
    assetUrl: options.assetUrl,
    provenance: { origin: "debian", components },
  };
}

const sourceLine = (s: { file: string; digest: string; url: string }) =>
  `  ${s.file} ${s.digest}\n    ${s.url}`;

/** The human-readable LIBRARIES.txt. */
export function appImageText(inv: AppImageInventory): string {
  const lines = [
    "Third-party libraries in this AppImage",
    "",
    "The AppImage carries the WebKitGTK, GTK and GStreamer libraries (and the",
    "GStreamer plugins the app uses to play audio) from the Ubuntu packages",
    "listed below, unmodified except for their library search path. Each",
    "package's copyright and license terms are in copyright/<package>, and the",
    "license texts they refer to are in common-licenses/.",
    "",
    "The exact source of every package below, Ubuntu patches included, is",
    "attached to the fazer.ai reader release this AppImage comes from, as one",
    "archive:",
    `  ${inv.assetUrl}`,
  ];
  for (const c of inv.provenance.components) {
    lines.push(
      "",
      `${c.package} ${c.packageVersion}`,
      `Source package: ${c.recipe.split("/+source/")[1]?.replace("/", " ")}`,
      `License: ${c.license}`,
      `Recipe: ${c.recipe}`,
      `Files: ${c.files.join(", ")}`,
      "Source:",
      ...c.sources.map(sourceLine),
    );
  }
  for (const tool of TOOLS) {
    lines.push(
      "",
      tool.name,
      `Files: ${tool.files}`,
      `License: ${tool.license}, see ${tool.texts.join(" and ")}`,
      `Source: ${tool.url}`,
    );
  }
  return `${lines.join("\n")}\n`;
}

/** Writes LIBRARIES.txt, PROVENANCE.json, the copyright file of every
 *  package, the common licenses and the AppImage tool licenses into the
 *  AppDir. Fails when a package has no copyright file. */
export function writeAppImageNotices(
  appDir: string,
  inv: AppImageInventory,
  options: { sysRoot?: string; licenses?: string } = {},
) {
  const sysRoot = options.sysRoot ?? "/";
  const licenses =
    options.licenses ?? resolve(import.meta.dir, "../../../licenses/appimage");
  const missing = inv.provenance.components
    .map((c) => c.package)
    .filter(
      (pkg) => !existsSync(join(sysRoot, "usr/share/doc", pkg, "copyright")),
    );
  if (missing.length > 0) {
    fail(`no copyright file for ${missing.join(", ")}`);
  }
  const notices = join(appDir, NOTICES_DIR);
  mkdirSync(join(notices, "copyright"), { recursive: true });
  mkdirSync(join(notices, "common-licenses"), { recursive: true });
  for (const c of inv.provenance.components) {
    copyFileSync(
      realpathSync(join(sysRoot, "usr/share/doc", c.package, "copyright")),
      join(notices, "copyright", c.package),
    );
  }
  const common = join(sysRoot, "usr/share/common-licenses");
  for (const name of readdirSync(common)) {
    const path = realpathSync(join(common, name));
    if (statSync(path).isFile()) {
      copyFileSync(path, join(notices, "common-licenses", name));
    }
  }
  for (const text of TOOLS.flatMap((t) => t.texts)) {
    copyFileSync(join(licenses, text), join(notices, text));
  }
  writeFileSync(join(notices, "LIBRARIES.txt"), appImageText(inv));
  writeFileSync(
    join(notices, "PROVENANCE.json"),
    `${JSON.stringify(inv, null, 2)}\n`,
  );
}

const digestOf = (path: string, algo: string) =>
  createHash(algo).update(readFileSync(path)).digest("hex");

/** Checks a final, unpacked AppImage: every library in it has a package,
 *  a copyright file and its exact source in `sourcesDir`, whose name (the
 *  release asset) is the one LIBRARIES.txt points at. */
export function checkAppImage(
  appDir: string,
  sourcesDir: string,
  asset = basename(sourcesDir),
  mainBinary = "fazer-ai-reader",
) {
  const notices = join(appDir, NOTICES_DIR);
  const provenancePath = join(notices, "PROVENANCE.json");
  if (!existsSync(provenancePath)) fail(`the AppImage has no ${NOTICES_DIR}`);
  const inv: AppImageInventory = JSON.parse(
    readFileSync(provenancePath, "utf8"),
  );
  const text = readFileSync(join(notices, "LIBRARIES.txt"), "utf8");
  if (!text.includes(`/${asset}`) || basename(inv.assetUrl) !== asset) {
    fail(`LIBRARIES.txt does not point at the release asset ${asset}`);
  }
  const covered = new Set(inv.provenance.components.flatMap((c) => c.files));
  const uncovered = listAppDir(appDir).filter(
    (rel) => classify(rel, mainBinary) === "package" && !covered.has(rel),
  );
  if (uncovered.length > 0) {
    fail(`no package recorded for ${uncovered.join(", ")}`);
  }
  for (const c of inv.provenance.components) {
    if (!existsSync(join(notices, "copyright", c.package))) {
      fail(`no copyright file for ${c.package}`);
    }
    for (const s of c.sources) {
      const path = join(sourcesDir, s.file);
      if (!existsSync(path)) fail(`${asset} has no ${s.file}`);
      const [algo, expected] = s.digest.split(":");
      if (digestOf(path, algo) !== expected) {
        fail(`${asset}/${s.file} has the wrong ${algo}`);
      }
    }
  }
  if (readdirSync(join(notices, "common-licenses")).length === 0) {
    fail("the AppImage has no common-licenses");
  }
  for (const text of TOOLS.flatMap((t) => t.texts)) {
    if (!existsSync(join(notices, text))) fail(`the AppImage has no ${text}`);
  }
}
