// Makes one source release asset of a build: downloads and checks the
// archives a provenance lists (fetch-gpl-sources.ts), packs them as a
// reproducible tar (pack-sources.ts), and names the tar after its own
// SHA-256: <prefix>_<kind>-<12 hex>.tar. Anything that changes the bytes,
// a formula revision recorded in PROVENANCE.json included, changes the
// name, so the uploader never meets the same name with other bytes. This
// runs before the notices are written, since SOURCE.txt and LIBRARIES.txt
// point at the name.
//
// usage: bun scripts/ci/source-asset.ts <provenance.json> --kind gpl-sources|appimage-sources \
//          --prefix <prefix> --out-dir <dir> --env-out <file> [--without-espeak-data]
// Prints the asset name on stdout and appends GPL_SOURCES_ASSET=<name> (or
// APPIMAGE_SOURCES_ASSET) to --env-out ($GITHUB_ENV in CI).

import { createHash } from "node:crypto";
import {
  appendFileSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
} from "node:fs";
import { join } from "node:path";
import { fetchSources } from "./fetch-gpl-sources";
import type { Provenance } from "./gpl/lib";
import { packSources } from "./pack-sources";

export type SourceKind = "gpl-sources" | "appimage-sources";

/** Packs `dir` into `outDir` and names the tar after its SHA-256. */
export function packSourceAsset(
  dir: string,
  prefix: string,
  kind: SourceKind,
  outDir: string,
): { name: string; path: string } {
  mkdirSync(outDir, { recursive: true });
  const packing = join(outDir, `.${kind}.packing.tar`);
  packSources(dir, packing);
  const digest = createHash("sha256")
    .update(readFileSync(packing))
    .digest("hex");
  const name = `${prefix}_${kind}-${digest.slice(0, 12)}.tar`;
  const path = join(outDir, name);
  rmSync(path, { force: true });
  renameSync(packing, path);
  return { name, path };
}

if (import.meta.main) {
  const USAGE =
    "usage: source-asset.ts <provenance.json> --kind gpl-sources|appimage-sources --prefix <prefix> --out-dir <dir> --env-out <file> [--without-espeak-data]";
  const args = process.argv.slice(2);
  const flags = ["--kind", "--prefix", "--out-dir", "--env-out"];
  const value = (flag: string) => {
    const at = args.indexOf(flag);
    const v = at >= 0 ? args[at + 1] : undefined;
    if (!v || v.startsWith("--")) throw new Error(USAGE);
    return v;
  };
  const kind = value("--kind");
  if (kind !== "gpl-sources" && kind !== "appimage-sources") {
    throw new Error(USAGE);
  }
  const prefix = value("--prefix");
  const outDir = value("--out-dir");
  const envOut = value("--env-out");
  const [provenancePath] = args.filter(
    (a, i) => !a.startsWith("--") && !flags.includes(args[i - 1]),
  );
  if (!provenancePath) throw new Error(USAGE);
  const provenance: Provenance = JSON.parse(
    readFileSync(provenancePath, "utf8"),
  );
  const dir = join(outDir, kind);
  rmSync(dir, { recursive: true, force: true });
  await fetchSources(provenance, dir, !args.includes("--without-espeak-data"));
  const { name } = packSourceAsset(dir, prefix, kind, outDir);
  const variable =
    kind === "gpl-sources" ? "GPL_SOURCES_ASSET" : "APPIMAGE_SOURCES_ASSET";
  appendFileSync(envOut, `${variable}=${name}\n`);
  console.log(name);
}
