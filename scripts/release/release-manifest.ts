// The sources manifest of a build, and the check that gates publishing a
// release on it.
//
// Every build uploads, after its source archives and before its installers,
// a <prefix>_sources.json asset that maps each installer (by asset name) to
// the source assets its SOURCE.txt and LIBRARIES.txt point at. Before the
// draft is published, `check` lists the release and fails unless every
// installer is in a manifest, every installer a manifest names is in the
// release, and every source asset it points at is fully uploaded.
//
// usage:
//   bun scripts/release/release-manifest.ts write --out <file> --gpl <asset> \
//     [--appimage <asset>] <installer>...
//   GITHUB_TOKEN=... bun scripts/release/release-manifest.ts check \
//     --repo <owner/name> (--release-id <id> | --tag <tag>)

import { appendFileSync, writeFileSync } from "node:fs";
import { assetName } from "./upload-assets";

export interface Manifest {
  installers: Record<string, string[]>;
}

export const isManifest = (name: string) => name.endsWith("_sources.json");
const isSource = (name: string) =>
  /_(gpl|appimage)-sources(-[0-9a-f]+)?\.tar$/.test(name);

export function buildManifest(
  installers: string[],
  gplAsset: string,
  appimageAsset?: string,
): Manifest {
  const out: Manifest = { installers: {} };
  for (const file of installers) {
    const sources = [gplAsset];
    if (file.endsWith(".AppImage")) {
      if (!appimageAsset) throw new Error(`${file} needs its AppImage sources`);
      sources.push(appimageAsset);
    }
    out.installers[assetName(file)] = sources;
  }
  return out;
}

/** Problems that make the draft unfit to publish (empty when it is fit). */
export function checkRelease(
  assets: Array<{ name: string; state: string }>,
  manifests: Manifest[],
): string[] {
  if (manifests.length === 0) return ["the release has no sources manifest"];
  const byName = new Map(assets.map((a) => [a.name, a]));
  const described = new Map<string, string[]>();
  for (const m of manifests)
    for (const [installer, sources] of Object.entries(m.installers))
      described.set(installer, sources);
  const problems: string[] = [];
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
  for (const [installer, sources] of described) {
    if (!byName.has(installer)) {
      problems.push(
        `${installer} is in a sources manifest but not in the release`,
      );
      continue;
    }
    for (const source of sources) {
      const asset = byName.get(source);
      if (!asset)
        problems.push(
          `${installer} points at ${source}, which is not in the release`,
        );
      else if (asset.state !== "uploaded")
        problems.push(
          `${installer} points at ${source}, which is not fully uploaded (${asset.state})`,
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
    const gpl = value("--gpl");
    const installers = args.filter(
      (a, i) => !a.startsWith("--") && !valueFlags.includes(args[i - 1]),
    );
    if (!out || !gpl || installers.length === 0) {
      throw new Error(
        "usage: release-manifest.ts write --out <file> --gpl <asset> [--appimage <asset>] <installer>...",
      );
    }
    const manifest = buildManifest(installers, gpl, value("--appimage"));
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
    ).json()) as Array<{ id: number; name: string; state: string }>;
    const manifests: Manifest[] = [];
    for (const a of assets.filter((x) => isManifest(x.name))) {
      const response = await github(
        `/repos/${repo}/releases/assets/${a.id}`,
        token,
        "application/octet-stream",
      );
      manifests.push((await response.json()) as Manifest);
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
