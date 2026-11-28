// Downloads the exact source archives a provenance file lists (upstream
// tarballs, and for Debian/Ubuntu the source package with the distro
// patches), plus the pinned source of the tracked eSpeak NG data, checks
// each digest, and writes them with PROVENANCE.json and SHA256SUMS to
// <out>. scripts/ci/source-asset.ts packs <out> into this build's release
// asset.
//
// usage: bun scripts/ci/fetch-gpl-sources.ts <provenance.json> <out> [--without-espeak-data]
//   --without-espeak-data  for a provenance that is not about eSpeak NG
//                          (the AppImage libraries)

import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { espeakDataSource, type Provenance, type SourceFile } from "./gpl/lib";

/** Logs go to stderr, so a caller can print a result on stdout. */
export async function fetchSources(
  provenance: Provenance,
  out: string,
  withData: boolean,
) {
  const wanted: SourceFile[] = provenance.components.flatMap((c) => c.sources);
  if (withData) wanted.push(espeakDataSource());
  mkdirSync(out, { recursive: true });
  const sums: string[] = [];
  const seen = new Map<string, string>();
  for (const source of wanted) {
    const known = seen.get(source.file);
    if (known !== undefined) {
      if (known !== source.digest) {
        throw new Error(
          `${source.file} is listed with two digests (${known} and ${source.digest})`,
        );
      }
      continue;
    }
    seen.set(source.file, source.digest);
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
    console.error(`${source.file} (${data.length} bytes) verified`);
  }
  writeFileSync(
    join(out, "PROVENANCE.json"),
    `${JSON.stringify(provenance, null, 2)}\n`,
  );
  writeFileSync(join(out, "SHA256SUMS"), `${sums.join("\n")}\n`);
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const [provenancePath, out] = args.filter((a) => !a.startsWith("--"));
  if (!provenancePath || !out) {
    throw new Error(
      "usage: fetch-gpl-sources.ts <provenance.json> <out> [--without-espeak-data]",
    );
  }
  const provenance: Provenance = JSON.parse(
    readFileSync(provenancePath, "utf8"),
  );
  await fetchSources(provenance, out, !args.includes("--without-espeak-data"));
}
