// Uploads verified installers and source archives to a draft GitHub
// release, and confirms GitHub holds every byte of each. Runs only after
// every installer of the build passed verify-bundle.ts, so nothing
// unverified reaches the release.
//
// It only ever changes a draft: a published release is refused before any
// change. An asset with the same name (a re-run of the job) is replaced,
// except with --immutable: the source archives are named after what they
// hold and packed reproducibly, so one already complete in the draft with
// the same SHA-256 is kept, and the installers that point at it stay valid.
// A complete one with other bytes stops the upload (something replaced it),
// and a half-uploaded one is replaced.
//
// usage: GITHUB_TOKEN=... bun scripts/release/upload-assets.ts \
//          --repo <owner/name> --release-id <id> [--immutable] <file>...

import { createHash } from "node:crypto";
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
  /** Keep a complete asset of the same name instead of replacing it. */
  immutable?: boolean;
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
  const release = await http(`${api}/${options.releaseId}`, { headers });
  if (!release.ok)
    throw new Error(`reading the release: HTTP ${release.status}`);
  if ((await release.json()).draft !== true) {
    throw new Error(
      `release ${options.releaseId} is not a draft: a published release is never changed`,
    );
  }
  const listed = await http(`${api}/${options.releaseId}/assets?per_page=100`, {
    headers,
  });
  if (!listed.ok) throw new Error(`listing assets: HTTP ${listed.status}`);
  const existing = (await listed.json()) as Array<{
    id: number;
    name: string;
    state?: string;
    digest?: string;
  }>;
  for (const file of options.files) {
    const name = assetName(file);
    const old = existing.find((a) => a.name === name);
    if (old && options.immutable && old.state === "uploaded") {
      const local = `sha256:${createHash("sha256").update(readFileSync(file)).digest("hex")}`;
      if (old.digest !== local) {
        throw new Error(
          `${name} is already in the release with other bytes (${old.digest ?? "no digest"}, this build has ${local}). Delete it from the draft only if it is not what an uploaded installer points at, then rerun.`,
        );
      }
      console.log(
        `${name} is already in the release with the same SHA-256, kept`,
      );
      continue;
    }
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
    const confirmed = (await uploaded.json()) as {
      state?: string;
      size?: number;
    };
    if (confirmed.state !== "uploaded" || confirmed.size !== body.byteLength) {
      throw new Error(
        `uploading ${name}: GitHub holds ${confirmed.size} of ${body.byteLength} bytes (state ${confirmed.state})`,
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
    (a, i) =>
      !a.startsWith("--") && !["--repo", "--release-id"].includes(args[i - 1]),
  );
  const token = process.env.GITHUB_TOKEN;
  if (!token) throw new Error("GITHUB_TOKEN is not set");
  if (files.length === 0) throw new Error("no files to upload");
  await uploadAssets({
    repo,
    releaseId,
    files,
    token,
    immutable: args.includes("--immutable"),
  });
}
