// Downloads the exact source archives a provenance file lists (upstream
// tarballs, and for Debian/Ubuntu the source package with the distro
// patches), checks each digest, and writes them with a SHA256SUMS file to
// <out>, ready to be attached to the release.
//
// usage: bun scripts/ci/fetch-gpl-sources.ts <provenance.json> <out>

import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Provenance } from "./gpl/lib";

const [provenancePath, out] = process.argv.slice(2);
if (!provenancePath || !out) {
  throw new Error("usage: fetch-gpl-sources.ts <provenance.json> <out>");
}
const provenance: Provenance = JSON.parse(readFileSync(provenancePath, "utf8"));
mkdirSync(out, { recursive: true });
const sums: string[] = [];
const seen = new Set<string>();
for (const component of provenance.components) {
  for (const source of component.sources) {
    if (seen.has(source.file)) continue;
    seen.add(source.file);
    const response = await fetch(source.url);
    if (!response.ok) {
      throw new Error(`${source.url}: HTTP ${response.status}`);
    }
    const data = Buffer.from(await response.arrayBuffer());
    const [algo, expected] = source.digest.split(":");
    const actual = createHash(algo).update(data).digest("hex");
    if (actual !== expected) {
      throw new Error(
        `${source.file}: ${algo} is ${actual}, expected ${expected}`,
      );
    }
    writeFileSync(join(out, source.file), data);
    sums.push(
      `${createHash("sha256").update(data).digest("hex")}  ${source.file}`,
    );
    console.log(`${source.file} (${data.length} bytes) verified`);
  }
}
writeFileSync(
  join(out, "PROVENANCE.json"),
  `${JSON.stringify(provenance, null, 2)}\n`,
);
writeFileSync(join(out, "SHA256SUMS"), `${sums.join("\n")}\n`);
