// Inventories the third-party libraries in an extracted AppImage (the
// squashfs-root), writes their notices into it before it is repacked, and
// writes the provenance fetch-gpl-sources.ts downloads the sources from.
// Fails when a library no Ubuntu package owns, or a package without a
// copyright file, would ship.
//
// usage: bun scripts/ci/appimage-licenses.ts <squashfs-root> <provenance-out.json> \
//          --main-binary <name> --asset-url <url>

import { mkdirSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import {
  appImageInventory,
  writeAppImageNotices,
  type RunAll,
} from "./gpl/appimage";

function flag(args: string[], name: string): string {
  const at = args.indexOf(name);
  const value = at >= 0 ? args[at + 1] : undefined;
  if (!value || value.startsWith("--")) {
    throw new Error(
      "usage: appimage-licenses.ts <squashfs-root> <provenance-out.json> --main-binary <name> --asset-url <url>",
    );
  }
  return value;
}

const args = process.argv.slice(2);
const mainBinary = flag(args, "--main-binary");
const assetUrl = flag(args, "--asset-url");
const [appDir, out] = args.filter(
  (a, i) => !a.startsWith("--") && !args[i - 1]?.startsWith("--"),
);
if (!appDir || !out) flag([], "--missing");

const runAll: RunAll = (cmd) => {
  const result = Bun.spawnSync(cmd, { stderr: "pipe" });
  return { code: result.exitCode ?? 1, out: result.stdout.toString() };
};

const inv = appImageInventory(appDir, { mainBinary, assetUrl }, runAll);
writeAppImageNotices(appDir, inv);
mkdirSync(dirname(out), { recursive: true });
writeFileSync(out, `${JSON.stringify(inv.provenance, null, 2)}\n`);
for (const c of inv.provenance.components) {
  console.log(`${c.package} ${c.packageVersion}: ${c.files.length} files`);
}
