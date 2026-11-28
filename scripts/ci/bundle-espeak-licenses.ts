// Writes the license texts, SOURCE.txt and PROVENANCE.json of the bundled
// eSpeak NG next to its binaries, from the provenance recorded when they
// were copied. Fails when a bundled binary has no provenance.
//
// usage: bun scripts/ci/bundle-espeak-licenses.ts <dest> <provenance.json> \
//          --release-download <url> --asset-prefix <prefix> --env-out <file>
//   --release-download  the release download URL (.../releases/download/<tag>)
//   --asset-prefix      the build's asset prefix (app_version_target)
//   --env-out           file the GPL_SOURCES_ASSET=<name> line is appended
//                       to ($GITHUB_ENV in CI)
// The source asset is named after the archives it holds (sourceAssetName).

import {
  appendFileSync,
  copyFileSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import {
  checkCoverage,
  espeakDataSource,
  licenseFiles,
  sourceAssetName,
  sourceText,
  type Provenance,
} from "./gpl/lib";

const USAGE =
  "usage: bundle-espeak-licenses.ts <dest> <provenance.json> --release-download <url> --asset-prefix <prefix> --env-out <file>";
const args = process.argv.slice(2);
const flags = ["--release-download", "--asset-prefix", "--env-out"];
const value = (flag: string) => {
  const at = args.indexOf(flag);
  const v = at >= 0 ? args[at + 1] : undefined;
  if (!v || v.startsWith("--")) throw new Error(USAGE);
  return v;
};
const releaseDownload = value("--release-download");
const prefix = value("--asset-prefix");
const envOut = value("--env-out");
const [dest, provenancePath] = args.filter(
  (a, i) => !a.startsWith("--") && !flags.includes(args[i - 1]),
);
if (!dest || !provenancePath) throw new Error(USAGE);

const licenses = resolve(import.meta.dir, "../../licenses");
const provenance: Provenance = JSON.parse(readFileSync(provenancePath, "utf8"));
checkCoverage(readdirSync(dest), provenance);
const asset = sourceAssetName(prefix, "gpl-sources", [
  ...provenance.components.flatMap((c) => c.sources),
  espeakDataSource(),
]);
for (const [from, to] of licenseFiles(provenance)) {
  copyFileSync(join(licenses, from), join(dest, to));
}
writeFileSync(
  join(dest, "SOURCE.txt"),
  sourceText(provenance, `${releaseDownload}/${asset}`),
);
writeFileSync(
  join(dest, "PROVENANCE.json"),
  `${JSON.stringify(provenance, null, 2)}\n`,
);
appendFileSync(envOut, `GPL_SOURCES_ASSET=${asset}\n`);
console.log(
  `licenses and provenance written to ${dest}, sources asset ${asset}`,
);
