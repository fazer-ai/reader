// Checks a built installer before it is published: the notices are in it,
// every bundled GPL component has resolvable source for its exact package,
// the eSpeak NG data matches its recorded provenance, and the packaged
// eSpeak NG runs.
//
// usage: bun scripts/release/verify-bundle.ts <artifact> [--sources <dir>]
//   <artifact>  a .app directory, a .deb, a Windows .exe/.msi (opened with
//               7z), or a directory that holds the app's resources
//   --sources   the gpl-sources directory of the same build. Without it,
//               each source URL must answer instead.

import { createHash } from "node:crypto";
import {
  existsSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  statSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { checkCoverage, type Provenance } from "../ci/gpl/lib";

const root = resolve(import.meta.dir, "../..");

export class VerifyError extends Error {}

function check(ok: boolean, message: string) {
  if (!ok) throw new VerifyError(message);
}

/** Directory holding espeak-ng-data inside an unpacked artifact. */
export function findResources(dir: string, depth = 0): string | null {
  if (depth > 8 || !existsSync(dir) || !statSync(dir).isDirectory())
    return null;
  const entries = readdirSync(dir);
  if (entries.includes("espeak-ng-data") && entries.includes("espeak-ng"))
    return dir;
  for (const entry of entries) {
    const found = findResources(join(dir, entry), depth + 1);
    if (found) return found;
  }
  return null;
}

function unpack(artifact: string): string {
  if (statSync(artifact).isDirectory()) return artifact;
  const out = mkdtempSync(join(tmpdir(), "verify-bundle-"));
  const cmd = artifact.endsWith(".deb")
    ? ["dpkg-deb", "-x", artifact, out]
    : ["7z", "x", "-y", `-o${out}`, artifact];
  const result = Bun.spawnSync(cmd, { stderr: "pipe" });
  check(
    result.exitCode === 0,
    `could not unpack ${artifact}: ${result.stderr.toString()}`,
  );
  return out;
}

function digestOf(path: string, algo: string): string {
  return createHash(algo).update(readFileSync(path)).digest("hex");
}

export interface VerifyOptions {
  sources?: string;
  /** Checks a source URL answers (overridable in tests). */
  resolvable?: (url: string) => Promise<boolean>;
  /** Runs the packaged eSpeak NG (overridable in tests). */
  run?: (
    cmd: string[],
    env: Record<string, string>,
  ) => { code: number; out: string };
}

async function urlAnswers(url: string): Promise<boolean> {
  const response = await fetch(url, { method: "HEAD", redirect: "follow" });
  return response.ok;
}

function runCommand(cmd: string[], env: Record<string, string>) {
  const result = Bun.spawnSync(cmd, {
    env: { ...process.env, ...env },
    stderr: "pipe",
  });
  return { code: result.exitCode ?? 1, out: result.stdout.toString() };
}

export async function verifyResources(
  resources: string,
  options: VerifyOptions = {},
) {
  const notices = join(resources, "THIRD-PARTY-NOTICES.txt");
  check(existsSync(notices), "THIRD-PARTY-NOTICES.txt is missing");
  const text = readFileSync(notices, "utf8");
  for (const needle of [
    "ONNX Runtime",
    "MPL-2.0 crates",
    "eSpeak NG data",
    "Rust crates",
  ]) {
    check(
      text.includes(needle),
      `THIRD-PARTY-NOTICES.txt has no ${needle} section`,
    );
  }

  // The eSpeak NG data is exactly what licenses/espeak-ng-data records.
  const data = join(resources, "espeak-ng-data");
  const sums = readFileSync(
    join(root, "licenses/espeak-ng-data/SHA256SUMS"),
    "utf8",
  )
    .trim()
    .split("\n")
    .map((line) => [line.slice(0, 64), line.slice(66)]);
  for (const [sum, file] of sums) {
    const path = join(data, file);
    check(existsSync(path), `espeak-ng-data/${file} is missing`);
    check(
      digestOf(path, "sha256") === sum,
      `espeak-ng-data/${file} differs from its provenance`,
    );
  }

  const espeak = join(resources, "espeak-ng");
  for (const file of ["COPYING", "SOURCE.txt", "PROVENANCE.json"]) {
    check(existsSync(join(espeak, file)), `espeak-ng/${file} is missing`);
  }
  const provenance: Provenance = JSON.parse(
    readFileSync(join(espeak, "PROVENANCE.json"), "utf8"),
  );
  checkCoverage(readdirSync(espeak), provenance);
  if (provenance.components.some((c) => c.name === "pcaudiolib")) {
    check(
      existsSync(join(espeak, "COPYING.pcaudiolib")),
      "espeak-ng/COPYING.pcaudiolib is missing",
    );
  }

  // Every source archive is attached to the build, or at least answers.
  const resolvable = options.resolvable ?? urlAnswers;
  for (const component of provenance.components) {
    for (const source of component.sources) {
      if (options.sources) {
        const path = join(options.sources, source.file);
        check(existsSync(path), `gpl-sources has no ${source.file}`);
        const [algo, expected] = source.digest.split(":");
        check(
          digestOf(path, algo) === expected,
          `gpl-sources/${source.file} has the wrong ${algo}`,
        );
      } else {
        check(await resolvable(source.url), `${source.url} does not answer`);
      }
    }
  }

  // The packaged eSpeak NG runs and turns pt-BR text into phonemes.
  const binary = ["espeak-ng", "espeak-ng.exe"]
    .map((b) => join(espeak, b))
    .find(existsSync);
  check(!!binary, "the packaged espeak-ng is missing");
  const run = options.run ?? runCommand;
  const result = run(
    [
      binary!,
      `--path=${resources}`,
      "-q",
      "-x",
      "-v",
      "pt-br",
      "teste de leitura",
    ],
    {
      LD_LIBRARY_PATH: espeak,
    },
  );
  check(
    result.code === 0 && result.out.trim().length > 0,
    "the packaged espeak-ng did not run",
  );
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const at = args.indexOf("--sources");
  const sources = at >= 0 ? args[at + 1] : undefined;
  const artifacts = args.filter((_, i) => i !== at && i !== at + 1);
  if (artifacts.length === 0)
    throw new Error("usage: verify-bundle.ts <artifact>... [--sources <dir>]");
  for (const artifact of artifacts) {
    const resources = findResources(unpack(artifact));
    if (!resources)
      throw new VerifyError(`no app resources found in ${artifact}`);
    await verifyResources(resources, { sources });
    console.log(
      `${artifact}: notices, provenance, sources and espeak-ng verified`,
    );
  }
}
