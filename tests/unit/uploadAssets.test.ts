import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { assetName, uploadAssets } from "../../scripts/release/upload-assets";

const sha = (s: string) => createHash("sha256").update(s).digest("hex");
const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true });
});

interface Call {
  method: string;
  url: string;
  body?: number;
}

function fakeGitHub(
  existing: Array<{
    id: number;
    name: string;
    state?: string;
    digest?: string;
  }>,
  uploadedSize?: number,
  draft = true,
) {
  const calls: Call[] = [];
  const fetcher = async (url: string | URL | Request, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    const body = init?.body as Uint8Array | undefined;
    calls.push({ method, url: String(url), body: body?.byteLength });
    if (method === "GET" && /\/releases\/\d+$/.test(String(url)))
      return Response.json({ id: 1, draft });
    if (method === "GET") return Response.json(existing);
    if (method === "DELETE") return new Response(null, { status: 204 });
    return Response.json(
      { id: 99, state: "uploaded", size: uploadedSize ?? body?.byteLength },
      { status: 201 },
    );
  };
  return { calls, fetcher: fetcher as typeof fetch };
}

describe("upload-assets", () => {
  test("asset names follow GitHub's renaming of spaces", () => {
    expect(assetName("/x/fazer.ai reader_26.11.1_amd64.AppImage")).toBe(
      "fazer.ai.reader_26.11.1_amd64.AppImage",
    );
  });

  test("uploads each verified file to the draft, replacing a same-named asset", async () => {
    const dir = mkdtempSync(join(tmpdir(), "upload-"));
    dirs.push(dir);
    const deb = join(dir, "fazer.ai reader_1.0.0_amd64.deb");
    const tar = join(dir, "fazer-ai-reader_1.0.0_x86_64_gpl-sources.tar");
    writeFileSync(deb, "deb bytes");
    writeFileSync(tar, "tar");
    const gh = fakeGitHub([{ id: 7, name: "fazer.ai.reader_1.0.0_amd64.deb" }]);
    await uploadAssets({
      repo: "fazer-ai/reader",
      releaseId: "123",
      files: [deb, tar],
      token: "t",
      fetch: gh.fetcher,
    });
    expect(gh.calls).toEqual([
      {
        method: "GET",
        url: "https://api.github.com/repos/fazer-ai/reader/releases/123",
        body: undefined,
      },
      {
        method: "GET",
        url: "https://api.github.com/repos/fazer-ai/reader/releases/123/assets?per_page=100",
        body: undefined,
      },
      {
        method: "DELETE",
        url: "https://api.github.com/repos/fazer-ai/reader/releases/assets/7",
        body: undefined,
      },
      {
        method: "POST",
        url: "https://uploads.github.com/repos/fazer-ai/reader/releases/123/assets?name=fazer.ai.reader_1.0.0_amd64.deb",
        body: 9,
      },
      {
        method: "POST",
        url: "https://uploads.github.com/repos/fazer-ai/reader/releases/123/assets?name=fazer-ai-reader_1.0.0_x86_64_gpl-sources.tar",
        body: 3,
      },
    ]);
  });

  test("a missing file or a directory uploads nothing", async () => {
    const dir = mkdtempSync(join(tmpdir(), "upload-"));
    dirs.push(dir);
    const app = join(dir, "fazer.ai reader.app");
    mkdirSync(app);
    for (const files of [[join(dir, "missing.deb")], [app]]) {
      const gh = fakeGitHub([]);
      await expect(
        uploadAssets({
          repo: "fazer-ai/reader",
          releaseId: "1",
          files,
          token: "t",
          fetch: gh.fetcher,
        }),
      ).rejects.toThrow();
      expect(gh.calls.filter((c) => c.method !== "GET")).toEqual([]);
    }
  });

  test("a failed upload fails the step", async () => {
    const dir = mkdtempSync(join(tmpdir(), "upload-"));
    dirs.push(dir);
    const deb = join(dir, "a.deb");
    writeFileSync(deb, "x");
    const fetcher = (async (url: unknown, init?: RequestInit) =>
      (init?.method ?? "GET") === "GET"
        ? Response.json(
            /\/releases\/\d+$/.test(String(url)) ? { draft: true } : [],
          )
        : new Response("boom", { status: 422 })) as typeof fetch;
    await expect(
      uploadAssets({
        repo: "fazer-ai/reader",
        releaseId: "1",
        files: [deb],
        token: "t",
        fetch: fetcher,
      }),
    ).rejects.toThrow(/422/);
  });

  test("immutable assets already in the draft are kept, never replaced", async () => {
    const dir = mkdtempSync(join(tmpdir(), "upload-"));
    dirs.push(dir);
    const tar = join(dir, "x_gpl-sources-aaaaaaaaaaaa.tar");
    const other = join(dir, "x_appimage-sources-bbbbbbbbbbbb.tar");
    writeFileSync(tar, "tar");
    writeFileSync(other, "other");
    const gh = fakeGitHub([
      {
        id: 7,
        name: "x_gpl-sources-aaaaaaaaaaaa.tar",
        state: "uploaded",
        digest: `sha256:${sha("tar")}`,
      },
      { id: 8, name: "x_appimage-sources-bbbbbbbbbbbb.tar", state: "starter" },
    ]);
    await uploadAssets({
      repo: "fazer-ai/reader",
      releaseId: "1",
      files: [tar, other],
      token: "t",
      immutable: true,
      fetch: gh.fetcher,
    });
    // The identical one stays, the half-uploaded one is replaced.
    expect(
      gh.calls.map((c) => `${c.method} ${c.url.split("/").pop()}`),
    ).toEqual([
      "GET 1",
      "GET assets?per_page=100",
      "DELETE 8",
      "POST assets?name=x_appimage-sources-bbbbbbbbbbbb.tar",
    ]);
  });

  test("an immutable asset with other bytes under its name stops the upload", async () => {
    const dir = mkdtempSync(join(tmpdir(), "upload-"));
    dirs.push(dir);
    const tar = join(dir, "x_gpl-sources-aaaaaaaaaaaa.tar");
    writeFileSync(tar, "tar");
    const gh = fakeGitHub([
      {
        id: 7,
        name: "x_gpl-sources-aaaaaaaaaaaa.tar",
        state: "uploaded",
        digest: `sha256:${sha("another build")}`,
      },
    ]);
    await expect(
      uploadAssets({
        repo: "fazer-ai/reader",
        releaseId: "1",
        files: [tar],
        token: "t",
        immutable: true,
        fetch: gh.fetcher,
      }),
    ).rejects.toThrow(/other bytes/);
    expect(gh.calls.filter((c) => c.method !== "GET")).toEqual([]);
  });

  test("a published release is never changed", async () => {
    const dir = mkdtempSync(join(tmpdir(), "upload-"));
    dirs.push(dir);
    const deb = join(dir, "a.deb");
    writeFileSync(deb, "x");
    const gh = fakeGitHub(
      [{ id: 7, name: "a.deb", state: "uploaded" }],
      undefined,
      false,
    );
    await expect(
      uploadAssets({
        repo: "fazer-ai/reader",
        releaseId: "1",
        files: [deb],
        token: "t",
        fetch: gh.fetcher,
      }),
    ).rejects.toThrow(/not a draft/);
    expect(gh.calls.filter((c) => c.method !== "GET")).toEqual([]);
  });

  test("an upload GitHub does not confirm complete fails", async () => {
    const dir = mkdtempSync(join(tmpdir(), "upload-"));
    dirs.push(dir);
    const deb = join(dir, "a.deb");
    writeFileSync(deb, "12345");
    const gh = fakeGitHub([], 3);
    await expect(
      uploadAssets({
        repo: "fazer-ai/reader",
        releaseId: "1",
        files: [deb],
        token: "t",
        fetch: gh.fetcher,
      }),
    ).rejects.toThrow(/3 of 5 bytes/);
  });
});
