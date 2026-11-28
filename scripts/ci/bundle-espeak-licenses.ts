// Writes the license texts, SOURCE.txt and PROVENANCE.json of the bundled
// eSpeak NG next to its binaries, from the provenance recorded when they
// were copied. Fails when a bundled binary has no provenance.
//
// usage: bun scripts/ci/bundle-espeak-licenses.ts <dest> <provenance.json>

import {
  copyFileSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import {
  checkCoverage,
  licenseFiles,
  sourceText,
  type Provenance,
} from "./gpl/lib";

const [dest, provenancePath] = process.argv.slice(2);
if (!dest || !provenancePath) {
  throw new Error("usage: bundle-espeak-licenses.ts <dest> <provenance.json>");
}
const licenses = resolve(import.meta.dir, "../../licenses");
const provenance: Provenance = JSON.parse(readFileSync(provenancePath, "utf8"));
checkCoverage(readdirSync(dest), provenance);
for (const [from, to] of licenseFiles(provenance)) {
  copyFileSync(join(licenses, from), join(dest, to));
}
writeFileSync(join(dest, "SOURCE.txt"), sourceText(provenance));
writeFileSync(
  join(dest, "PROVENANCE.json"),
  `${JSON.stringify(provenance, null, 2)}\n`,
);
console.log(`licenses and provenance written to ${dest}`);
