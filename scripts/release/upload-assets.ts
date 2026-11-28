// Uploads verified installers and source archives to a draft GitHub
// release, replacing an asset with the same name (a re-run of the job).
// Runs only after every installer of the build passed verify-bundle.ts, so
// nothing unverified reaches the release.
//
// usage: GITHUB_TOKEN=... bun scripts/release/upload-assets.ts \
//          --repo <owner/name> --release-id <id> <file>...

import { existsSync, readFileSync, statSync } from "node:fs";
import { basename } from "node:path";

/** The name GitHub gives an uploaded file (it turns spaces into dots). */
export function assetName(file: string): string {
  return basename(file).replace(/ /g, ".");
}

export interface UploadOptions {
  repo: string;
  releaseId: string;
  files: string[];
  token: string;
  fetch?: typeof fetch;
}

export async function uploadAssets(options: UploadOptions) {
  const http = options.fetch ?? fetch;
  for (const file of options.files) {
    if (!existsSync(file) || !statSync(file).isFile()) {
      throw new Error(`${file} is not a file`);
    }
  }
  const headers = {
    Authorization: `Bearer ${options.token}`,
    Accept: "application/vnd.github+json",
    "X-GitHub-Api-Version": "2022-11-28",
  };
  const api = `https://api.github.com/repos/${options.repo}/releases`;
  const listed = await http(`${api}/${options.releaseId}/assets?per_page=100`, {
    headers,
  });
  if (!listed.ok) throw new Error(`listing assets: HTTP ${listed.status}`);
  const existing = (await listed.json()) as Array<{ id: number; name: string }>;
  for (const file of options.files) {
    const name = assetName(file);
    const old = existing.find((a) => a.name === name);
    if (old) {
      const deleted = await http(`${api}/assets/${old.id}`, {
        method: "DELETE",
        headers,
      });
      if (!deleted.ok) {
        throw new Error(`replacing ${name}: HTTP ${deleted.status}`);
      }
    }
    const body = new Uint8Array(readFileSync(file));
    const uploaded = await http(
      `https://uploads.github.com/repos/${options.repo}/releases/${options.releaseId}/assets?name=${encodeURIComponent(name)}`,
      {
        method: "POST",
        headers: { ...headers, "Content-Type": "application/octet-stream" },
        body,
      },
    );
    if (uploaded.status !== 201) {
      throw new Error(
        `uploading ${name}: HTTP ${uploaded.status} ${await uploaded.text()}`,
      );
    }
    console.log(`${name} (${body.byteLength} bytes) uploaded`);
  }
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const value = (flag: string) => {
    const at = args.indexOf(flag);
    const v = at >= 0 ? args[at + 1] : undefined;
    if (!v || v.startsWith("--")) {
      throw new Error(
        "usage: upload-assets.ts --repo <owner/name> --release-id <id> <file>...",
      );
    }
    return v;
  };
  const repo = value("--repo");
  const releaseId = value("--release-id");
  const files = args.filter(
    (a, i) => !a.startsWith("--") && !args[i - 1]?.startsWith("--"),
  );
  const token = process.env.GITHUB_TOKEN;
  if (!token) throw new Error("GITHUB_TOKEN is not set");
  if (files.length === 0) throw new Error("no files to upload");
  await uploadAssets({ repo, releaseId, files, token });
}
