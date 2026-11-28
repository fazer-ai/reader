// Writes the license texts, SOURCE.txt and PROVENANCE.json of the bundled
// eSpeak NG next to its binaries, from the provenance recorded when they
// were copied. Fails when a bundled binary has no provenance.
//
// usage: bun scripts/ci/bundle-espeak-licenses.ts <dest> <provenance.json> --asset-url <url>
//   --asset-url  the release asset of this build that holds the sources,
//                already packed and named by scripts/ci/source-asset.ts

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

const args = process.argv.slice(2);
const at = args.indexOf("--asset-url");
const assetUrl = at >= 0 ? args[at + 1] : undefined;
const [dest, provenancePath] = args.filter((_, i) => i !== at && i !== at + 1);
if (!dest || !provenancePath || !assetUrl || assetUrl.startsWith("--")) {
  throw new Error(
    "usage: bundle-espeak-licenses.ts <dest> <provenance.json> --asset-url <url>",
  );
}
const licenses = resolve(import.meta.dir, "../../licenses");
const provenance: Provenance = JSON.parse(readFileSync(provenancePath, "utf8"));
checkCoverage(readdirSync(dest), provenance);
for (const [from, to] of licenseFiles(provenance)) {
  copyFileSync(join(licenses, from), join(dest, to));
}
writeFileSync(join(dest, "SOURCE.txt"), sourceText(provenance, assetUrl));
writeFileSync(
  join(dest, "PROVENANCE.json"),
  `${JSON.stringify(provenance, null, 2)}\n`,
);
console.log(`licenses and provenance written to ${dest}`);
