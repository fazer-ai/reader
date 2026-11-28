// Records where each eSpeak NG / pcaudiolib file copied into the bundle came
// from, before anything rewrites it, and fails when that does not close.
//
// usage:
//   bun scripts/ci/espeak-provenance.ts homebrew <out.json> <file>=<copied-from>...
//   bun scripts/ci/espeak-provenance.ts debian   <out.json> <file>=<copied-from>...
//   bun scripts/ci/espeak-provenance.ts msi      <out.json> --msi <path> <file>...
// with the MSI pin in ESPEAK_MSI_VERSION, ESPEAK_MSI_URL, ESPEAK_MSI_SHA256,
// ESPEAK_SOURCE_URL and ESPEAK_SOURCE_SHA256.

import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import {
  debianProvenance,
  homebrewProvenance,
  msiProvenance,
  type Provenance,
  type Run,
} from "./gpl/lib";

const run: Run = (cmd) => {
  const result = Bun.spawnSync(cmd, { stderr: "pipe" });
  if (result.exitCode !== 0) {
    throw new Error(`${cmd.join(" ")} failed: ${result.stderr.toString()}`);
  }
  return result.stdout.toString();
};

function pairs(args: string[]): Record<string, string> {
  const copied: Record<string, string> = {};
  for (const arg of args) {
    const at = arg.indexOf("=");
    if (at <= 0) throw new Error(`expected <file>=<copied-from>, got ${arg}`);
    copied[arg.slice(0, at)] = realpathSync(arg.slice(at + 1));
  }
  return copied;
}

function env(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is not set`);
  return value;
}

const [origin, out, ...rest] = process.argv.slice(2);
let provenance: Provenance;
switch (origin) {
  case "homebrew":
    provenance = homebrewProvenance(pairs(rest), (formula) => {
      const json = JSON.parse(run(["brew", "info", "--json=v2", formula]));
      return json.formulae[0];
    });
    break;
  case "debian":
    provenance = debianProvenance(pairs(rest), run);
    break;
  case "msi": {
    const at = rest.indexOf("--msi");
    if (at < 0) throw new Error("msi needs --msi <path>");
    const msi = rest[at + 1];
    const files = rest.filter((_, i) => i !== at && i !== at + 1);
    provenance = msiProvenance(files, msi, {
      version: env("ESPEAK_MSI_VERSION"),
      msiUrl: env("ESPEAK_MSI_URL"),
      msiSha256: env("ESPEAK_MSI_SHA256"),
      sourceUrl: env("ESPEAK_SOURCE_URL"),
      sourceSha256: env("ESPEAK_SOURCE_SHA256"),
    });
    break;
  }
  default:
    throw new Error(`unknown origin ${origin}`);
}
mkdirSync(dirname(out), { recursive: true });
writeFileSync(out, `${JSON.stringify(provenance, null, 2)}\n`);
for (const c of provenance.components) {
  console.log(
    `${c.name} ${c.packageVersion} (${c.package}): ${c.files.join(", ")}`,
  );
}
