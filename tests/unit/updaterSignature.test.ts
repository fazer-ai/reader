import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  checkFeed,
  configuredPublicKey,
  EXPECTED_PLATFORMS,
  verifySignature,
} from "../../scripts/release/verify-updater.mjs";
import { RELEASES_PAGE_URL } from "../../src/lib/updates";

// Signed with a throwaway key made only for these fixtures, never the
// release key. src-tauri/src/updates.rs checks the same fixtures with the
// library the updater plugin uses.
const fixtures = join(
  import.meta.dir,
  "..",
  "..",
  "scripts",
  "release",
  "fixtures",
);
const payload = readFileSync(join(fixtures, "payload.txt"));
const signature = readFileSync(join(fixtures, "payload.txt.sig"), "utf8");
const testKey = readFileSync(join(fixtures, "test-key.pub"), "utf8").trim();

describe("verifySignature", () => {
  test("accepts the signed fixture", () => {
    expect(() => verifySignature(payload, signature, testKey)).not.toThrow();
  });

  test("rejects a tampered payload", () => {
    const tampered = Buffer.from(payload);
    tampered[0] ^= 1;
    expect(() => verifySignature(tampered, signature, testKey)).toThrow(
      "signature does not match the data",
    );
  });

  test("rejects a tampered trusted comment", () => {
    const lines = Buffer.from(signature, "base64").toString("utf8").split("\n");
    lines[2] = lines[2].replace("payload.txt", "payload.exe");
    const forged = Buffer.from(lines.join("\n")).toString("base64");
    expect(() => verifySignature(payload, forged, testKey)).toThrow(
      "global signature",
    );
  });

  test("rejects a signature from another key than the configured one", () => {
    expect(() =>
      verifySignature(payload, signature, configuredPublicKey()),
    ).toThrow("signed by key E18B6372122FC103, expected EAAD73EC5CF53D66");
  });
});

describe("checkFeed", () => {
  const version = "1.2.3";
  const repo = "fazer-ai/reader";
  const url = `https://github.com/${repo}/releases/download/v${version}/payload.txt`;
  const feedWith = (platforms: string[], entry = { url, signature }) => ({
    version,
    platforms: Object.fromEntries(platforms.map((p) => [p, entry])),
  });
  const readAsset = (name: string) => {
    if (name !== "payload.txt") throw new Error("missing");
    return payload;
  };

  test("passes a feed that covers every platform with valid signatures", () => {
    const feed = feedWith(EXPECTED_PLATFORMS);
    expect(
      checkFeed({ feed, version, repo, pubkey: testKey, readAsset }),
    ).toEqual([]);
  });

  test("reports a missing platform", () => {
    const feed = feedWith(EXPECTED_PLATFORMS.slice(1));
    expect(
      checkFeed({ feed, version, repo, pubkey: testKey, readAsset }),
    ).toEqual([`latest.json has no ${EXPECTED_PLATFORMS[0]}`]);
  });

  test("reports a signature that does not match the published asset", () => {
    const feed = feedWith(EXPECTED_PLATFORMS);
    const changed = () => Buffer.from("another build");
    const problems = checkFeed({
      feed,
      version,
      repo,
      pubkey: testKey,
      readAsset: changed,
    });
    expect(problems).toHaveLength(EXPECTED_PLATFORMS.length);
    expect(problems[0]).toContain("signature does not match the data");
  });

  test("reports a URL outside this release and a feed for another version", () => {
    const other = `https://github.com/someone/else/releases/download/v${version}/payload.txt`;
    const feed = { ...feedWith(["linux-x86_64"], { url: other, signature }) };
    const problems = checkFeed({
      feed: { ...feed, version: "1.2.2" },
      version,
      repo,
      pubkey: testKey,
      readAsset,
    });
    expect(problems).toContain("latest.json is for 1.2.2, expected 1.2.3");
    expect(problems.some((p) => p.startsWith("linux-x86_64: URL"))).toBe(true);
  });
});

test("the manual update page is the fazer.ai reader releases page", () => {
  expect(RELEASES_PAGE_URL).toBe(
    "https://github.com/fazer-ai/reader/releases/latest",
  );
});
