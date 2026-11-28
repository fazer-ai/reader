// Inventories the third-party libraries in an extracted AppImage (the
// squashfs-root), writes their notices into it before it is repacked, and
// writes the provenance fetch-gpl-sources.ts downloads the sources from.
// Fails when a library no Ubuntu package owns, or a package without a
// copyright file, would ship.
//
// usage: bun scripts/ci/appimage-licenses.ts <squashfs-root> <provenance-out.json> \
//          --main-binary <name> --release-download <url> --asset-prefix <prefix> \
//          --env-out <file>
// The sources asset is named after the archives it holds (sourceAssetName),
// and APPIMAGE_SOURCES_ASSET=<name> is appended to --env-out ($GITHUB_ENV).

import { appendFileSync, mkdirSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import {
  appImageInventory,
  writeAppImageNotices,
  type RunAll,
} from "./gpl/appimage";
import { sourceAssetName } from "./gpl/lib";

const USAGE =
  "usage: appimage-licenses.ts <squashfs-root> <provenance-out.json> --main-binary <name> --release-download <url> --asset-prefix <prefix> --env-out <file>";
const flags = [
  "--main-binary",
  "--release-download",
  "--asset-prefix",
  "--env-out",
];
const args = process.argv.slice(2);
const value = (flag: string) => {
  const at = args.indexOf(flag);
  const v = at >= 0 ? args[at + 1] : undefined;
  if (!v || v.startsWith("--")) throw new Error(USAGE);
  return v;
};
const mainBinary = value("--main-binary");
const releaseDownload = value("--release-download");
const prefix = value("--asset-prefix");
const envOut = value("--env-out");
const [appDir, out] = args.filter(
  (a, i) => !a.startsWith("--") && !flags.includes(args[i - 1]),
);
if (!appDir || !out) throw new Error(USAGE);

const runAll: RunAll = (cmd) => {
  const result = Bun.spawnSync(cmd, { stderr: "pipe" });
  return { code: result.exitCode ?? 1, out: result.stdout.toString() };
};

const inv = appImageInventory(appDir, { mainBinary, assetUrl: "" }, runAll);
const asset = sourceAssetName(
  prefix,
  "appimage-sources",
  inv.provenance.components.flatMap((c) => c.sources),
);
inv.assetUrl = `${releaseDownload}/${asset}`;
writeAppImageNotices(appDir, inv);
mkdirSync(dirname(out), { recursive: true });
writeFileSync(out, `${JSON.stringify(inv.provenance, null, 2)}\n`);
appendFileSync(envOut, `APPIMAGE_SOURCES_ASSET=${asset}\n`);
for (const c of inv.provenance.components) {
  console.log(`${c.package} ${c.packageVersion}: ${c.files.length} files`);
}
console.log(`sources asset ${asset}`);
