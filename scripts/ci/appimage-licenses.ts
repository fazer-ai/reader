// Third-party library notices of an extracted AppImage (the squashfs-root),
// in two steps around the sources asset:
//
//   inventory  lists every library linuxdeploy copied in, with its Ubuntu
//              package and exact source package, and writes the provenance
//              scripts/ci/source-asset.ts downloads, packs and names. Fails
//              when a library no Ubuntu package owns would ship.
//   notices    writes LIBRARIES.txt, the copyright files and the license
//              texts into the AppDir, pointing at the named asset. Fails
//              when a package has no copyright file.
//
// usage:
//   bun scripts/ci/appimage-licenses.ts inventory <squashfs-root> <provenance.json> --main-binary <name>
//   bun scripts/ci/appimage-licenses.ts notices <squashfs-root> <provenance.json> --asset-url <url>

import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import {
  appImageInventory,
  writeAppImageNotices,
  type RunAll,
} from "./gpl/appimage";
import type { Provenance } from "./gpl/lib";

const USAGE =
  "usage: appimage-licenses.ts inventory <squashfs-root> <provenance.json> --main-binary <name>\n" +
  "       appimage-licenses.ts notices <squashfs-root> <provenance.json> --asset-url <url>";
const [command, ...args] = process.argv.slice(2);
const value = (flag: string) => {
  const at = args.indexOf(flag);
  const v = at >= 0 ? args[at + 1] : undefined;
  if (!v || v.startsWith("--")) throw new Error(USAGE);
  return v;
};
const [appDir, provenancePath] = args.filter(
  (a, i) => !a.startsWith("--") && !args[i - 1]?.startsWith("--"),
);
if (!appDir || !provenancePath) throw new Error(USAGE);

if (command === "inventory") {
  const runAll: RunAll = (cmd) => {
    const result = Bun.spawnSync(cmd, { stderr: "pipe" });
    return { code: result.exitCode ?? 1, out: result.stdout.toString() };
  };
  const inv = appImageInventory(
    appDir,
    { mainBinary: value("--main-binary"), assetUrl: "" },
    runAll,
  );
  mkdirSync(dirname(provenancePath), { recursive: true });
  writeFileSync(provenancePath, `${JSON.stringify(inv.provenance, null, 2)}\n`);
  for (const c of inv.provenance.components) {
    console.log(`${c.package} ${c.packageVersion}: ${c.files.length} files`);
  }
} else if (command === "notices") {
  const provenance: Provenance = JSON.parse(
    readFileSync(provenancePath, "utf8"),
  );
  writeAppImageNotices(appDir, { assetUrl: value("--asset-url"), provenance });
  console.log(`notices written to ${appDir}`);
} else {
  throw new Error(USAGE);
}
