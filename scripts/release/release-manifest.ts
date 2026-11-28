// The sources manifest of a build, and the check that gates publishing a
// release on it.
//
// Every build uploads, after its source archives and before its installers,
// a <prefix>_sources.json asset with its target and, for each verified
// installer (by asset name), its SHA-256 and the source assets its
// SOURCE.txt and LIBRARIES.txt point at. Before the draft is published,
// `check` lists the release and fails unless:
// - every target of the release matrix has a manifest with every installer
//   format it builds (EXPECTED_FORMATS);
// - every installer in the release is in a manifest, is fully uploaded, and
//   has the SHA-256 its manifest recorded (a retry stopped between the
//   manifest and the installers leaves an old installer under the same name);
// - every installer a manifest names is in the release;
// - every source asset an installer points at is fully uploaded.
//
// usage:
//   bun scripts/release/release-manifest.ts write --out <file> --target <triple> \
//     --gpl <asset> [--appimage <asset>] <installer>...
//   GITHUB_TOKEN=... bun scripts/release/release-manifest.ts check \
//     --repo <owner/name> (--release-id <id> | --tag <tag>)

import { createHash } from "node:crypto";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { assetName } from "./upload-assets";

/** Installer formats each target of the release matrix (release.yml)
 *  uploads, by asset name suffix. */
export const EXPECTED_FORMATS: Record<string, string[]> = {
  "aarch64-apple-darwin": [".dmg", ".app.tar.gz"],
  "x86_64-unknown-linux-gnu": [".deb", ".rpm", ".AppImage"],
  "aarch64-unknown-linux-gnu": [".deb", ".rpm", ".AppImage"],
  "x86_64-pc-windows-msvc": [".msi", "-setup.exe"],
  "aarch64-pc-windows-msvc": [".msi", "-setup.exe"],
};

export interface Manifest {
  target: string;
  installers: Record<string, { sha256: string; sources: string[] }>;
}

export interface Asset {
  name: string;
  state: string;
  /** "sha256:<hex>", as the release assets API reports it. */
  digest?: string;
}

export const isManifest = (name: string) => name.endsWith("_sources.json");
const isSource = (name: string) =>
  /_(gpl|appimage)-sources(-[0-9a-f]+)?\.tar$/.test(name);

const sha256 = (path: string) =>
  createHash("sha256").update(readFileSync(path)).digest("hex");

export function buildManifest(
  target: string,
  installers: string[],
  gplAsset: string,
  appimageAsset?: string,
): Manifest {
  const out: Manifest = { target, installers: {} };
  for (const file of installers) {
    const sources = [gplAsset];
    if (file.endsWith(".AppImage")) {
      if (!appimageAsset) throw new Error(`${file} needs its AppImage sources`);
      sources.push(appimageAsset);
    }
    out.installers[assetName(file)] = { sha256: sha256(file), sources };
  }
  return out;
}

/** Problems that make the draft unfit to publish (empty when it is fit). */
export function checkRelease(assets: Asset[], manifests: Manifest[]): string[] {
  if (manifests.length === 0) return ["the release has no sources manifest"];
  const problems: string[] = [];
  for (const [target, formats] of Object.entries(EXPECTED_FORMATS)) {
    const m = manifests.find((x) => x.target === target);
    if (!m) {
      problems.push(`${target} has no sources manifest in the release`);
      continue;
    }
    for (const format of formats) {
      if (!Object.keys(m.installers).some((n) => n.endsWith(format)))
        problems.push(`${target} has no ${format} installer`);
    }
  }
  const byName = new Map(assets.map((a) => [a.name, a]));
  const described = new Map<string, Manifest["installers"][string]>();
  for (const m of manifests)
    for (const [installer, entry] of Object.entries(m.installers))
      described.set(installer, entry);
  for (const a of assets) {
    // Updater signatures and latest.json describe installers, they are not ones.
    if (
      isManifest(a.name) ||
      isSource(a.name) ||
      a.name.endsWith(".sig") ||
      a.name === "latest.json"
    )
      continue;
    if (!described.has(a.name))
      problems.push(`${a.name} is not in any sources manifest`);
  }
  for (const [installer, entry] of described) {
    const asset = byName.get(installer);
    if (!asset) {
      problems.push(
        `${installer} is in a sources manifest but not in the release`,
      );
      continue;
    }
    if (asset.state !== "uploaded") {
      problems.push(`${installer} is not fully uploaded (${asset.state})`);
    } else if (!asset.digest) {
      problems.push(`${installer} has no digest to compare`);
    } else if (asset.digest !== `sha256:${entry.sha256}`) {
      problems.push(
        `${installer} in the release is not the installer its manifest recorded (sha256 differs)`,
      );
    }
    for (const source of entry.sources) {
      const s = byName.get(source);
      if (!s)
        problems.push(
          `${installer} points at ${source}, which is not in the release`,
        );
      else if (s.state !== "uploaded")
        problems.push(
          `${installer} points at ${source}, which is not fully uploaded (${s.state})`,
        );
    }
  }
  return problems;
}

async function github(path: string, token: string, accept?: string) {
  const response = await fetch(`https://api.github.com${path}`, {
    headers: {
      Authorization: `Bearer ${token}`,
      Accept: accept ?? "application/vnd.github+json",
      "X-GitHub-Api-Version": "2022-11-28",
    },
  });
  if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`);
  return response;
}

if (import.meta.main) {
  const [command, ...args] = process.argv.slice(2);
  const valueFlags = [
    "--out",
    "--target",
    "--gpl",
    "--appimage",
    "--repo",
    "--release-id",
    "--tag",
  ];
  const value = (flag: string) => {
    const at = args.indexOf(flag);
    const v = at >= 0 ? args[at + 1] : undefined;
    return v && !v.startsWith("--") ? v : undefined;
  };
  if (command === "write") {
    const out = value("--out");
    const target = value("--target");
    const gpl = value("--gpl");
    const installers = args.filter(
      (a, i) => !a.startsWith("--") && !valueFlags.includes(args[i - 1]),
    );
    if (!out || !target || !gpl || installers.length === 0) {
      throw new Error(
        "usage: release-manifest.ts write --out <file> --target <triple> --gpl <asset> [--appimage <asset>] <installer>...",
      );
    }
    const manifest = buildManifest(
      target,
      installers,
      gpl,
      value("--appimage"),
    );
    writeFileSync(out, `${JSON.stringify(manifest, null, 2)}\n`);
  } else if (command === "check") {
    const repo = value("--repo");
    const token = process.env.GITHUB_TOKEN;
    if (!repo || !token) {
      throw new Error(
        "usage: GITHUB_TOKEN=... release-manifest.ts check --repo <owner/name> (--release-id <id> | --tag <tag>)",
      );
    }
    let id = value("--release-id");
    const tag = value("--tag");
    if (!id && tag) {
      // A draft has no tag yet, so look it up by its tag name in the list.
      const releases = (await (
        await github(`/repos/${repo}/releases?per_page=100`, token)
      ).json()) as Array<{ id: number; tag_name: string; draft: boolean }>;
      const found = releases.find((r) => r.tag_name === tag);
      if (!found) throw new Error(`no release with tag ${tag}`);
      id = String(found.id);
    }
    if (!id) throw new Error("check needs --release-id or --tag");
    const assets = (await (
      await github(`/repos/${repo}/releases/${id}/assets?per_page=100`, token)
    ).json()) as Array<Asset & { id: number }>;
    const manifests: Manifest[] = [];
    for (const a of assets.filter((x) => isManifest(x.name))) {
      const response = await github(
        `/repos/${repo}/releases/assets/${a.id}`,
        token,
        "application/octet-stream",
      );
      manifests.push((await response.json()) as Manifest);
    }
    // The assets API reports a sha256 digest. Should an asset come without
    // one, hash the uploaded bytes instead of skipping the comparison.
    for (const a of assets) {
      if (a.digest || a.state !== "uploaded" || isManifest(a.name)) continue;
      if (
        isSource(a.name) ||
        a.name.endsWith(".sig") ||
        a.name === "latest.json"
      )
        continue;
      const bytes = await (
        await github(
          `/repos/${repo}/releases/assets/${a.id}`,
          token,
          "application/octet-stream",
        )
      ).arrayBuffer();
      a.digest = `sha256:${createHash("sha256").update(Buffer.from(bytes)).digest("hex")}`;
    }
    const problems = checkRelease(assets, manifests);
    for (const p of problems) console.error(p);
    if (problems.length > 0) process.exit(1);
    console.log(
      `release ${id}: every installer has its source assets (${assets.length} assets)`,
    );
    if (process.env.GITHUB_OUTPUT && !value("--release-id")) {
      appendFileSync(process.env.GITHUB_OUTPUT, `release-id=${id}\n`);
    }
  } else {
    throw new Error("usage: release-manifest.ts write|check ...");
  }
}
