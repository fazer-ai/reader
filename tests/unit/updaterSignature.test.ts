import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  checkFeed,
  compareSemver,
  configuredPublicKey,
  EXPECTED_PLATFORMS,
  isRfc3339,
  isSemver,
  makeFeed,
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

describe("release feed", () => {
  const version = "1.2.3";
  const repo = "fazer-ai/reader";
  const base = `https://github.com/${repo}/releases/download/v${version}/`;
  // One asset per platform, as tauri-action names them on the release. They
  // all carry the fixture bytes, so every signature is valid on its own.
  const assetFor: Record<string, string> = {
    "darwin-aarch64": "fazer.ai.reader_aarch64.app.tar.gz",
    "darwin-x86_64": "fazer.ai.reader_x86_64.app.tar.gz",
    "linux-x86_64": "fazer.ai.reader_1.2.3_amd64.AppImage",
    "linux-aarch64": "fazer.ai.reader_1.2.3_aarch64.AppImage",
    "windows-x86_64": "fazer.ai.reader_1.2.3_x64-setup.exe",
    "windows-aarch64": "fazer.ai.reader_1.2.3_arm64-setup.exe",
  };
  const otherAssets = [
    "fazer.ai.reader_1.2.3_aarch64.dmg",
    "fazer.ai.reader_1.2.3_x64.dmg",
    "fazer.ai.reader_1.2.3_amd64.deb",
    "fazer.ai.reader_1.2.3_amd64.deb.sig",
    "fazer.ai.reader-1.2.3-1.x86_64.rpm",
    "fazer.ai.reader_1.2.3_x64_en-US.msi",
    "fazer.ai.reader_1.2.3_x64_en-US.msi.sig",
  ];
  const assetNames = [
    ...Object.values(assetFor).flatMap((name) => [name, `${name}.sig`]),
    ...otherAssets,
  ];
  const readAsset = (name: string) => {
    if (!assetNames.includes(name)) throw new Error("missing");
    return payload;
  };
  const make = (names = assetNames) =>
    makeFeed({
      assetNames: names,
      readSignature: () => signature,
      version,
      repo,
      pubDate: "2026-11-28T00:00:00.000Z",
    });
  const check = (feed: ReturnType<typeof make>, read = readAsset) =>
    checkFeed({ feed, version, repo, pubkey: testKey, readAsset: read });

  test("makes one entry per platform, pointing at its installer", () => {
    const feed = make();
    expect(Object.keys(feed.platforms).sort()).toEqual(
      [...EXPECTED_PLATFORMS].sort(),
    );
    for (const platform of EXPECTED_PLATFORMS) {
      expect(feed.platforms[platform].url).toBe(
        base + encodeURIComponent(assetFor[platform]),
      );
      expect(feed.platforms[platform].signature).toBe(signature.trim());
    }
    expect(feed.version).toBe(version);
  });

  test("refuses to make a feed without an installer or its signature", () => {
    const noSig = assetNames.filter((n) => !n.endsWith("_x64-setup.exe.sig"));
    expect(() => make(noSig)).toThrow(
      "windows-x86_64: fazer.ai.reader_1.2.3_x64-setup.exe has no",
    );
    const twice = [...assetNames, "other_1.2.3_amd64.AppImage"];
    expect(() => make(twice)).toThrow("linux-x86_64: expected one AppImage");
  });

  test("passes the feed it made", () => {
    expect(check(make())).toEqual([]);
  });

  // tauri-plugin-updater 2.9.0 parses pub_date as RFC 3339 and rejects the
  // whole manifest when it does not parse.
  test("refuses to make a feed with a date-only pub_date", () => {
    expect(() =>
      makeFeed({
        assetNames,
        readSignature: () => signature,
        version,
        repo,
        pubDate: "2026-11-28",
      }),
    ).toThrow("pub_date 2026-11-28 is not an RFC 3339 timestamp");
  });

  test("reports a feed whose pub_date the updater cannot parse", () => {
    for (const pubDate of ["2026-11-28", "2026-11-28 10:00:00", undefined]) {
      expect(check({ ...make(), pub_date: pubDate as string })).toEqual([
        `pub_date ${pubDate} is not an RFC 3339 timestamp`,
      ]);
    }
  });

  test("accepts RFC 3339 timestamps", () => {
    for (const pubDate of [
      "2026-11-28T00:00:00Z",
      "2026-11-28T10:20:30.123Z",
      "2026-11-28T10:20:30-03:00",
    ]) {
      expect(isRfc3339(pubDate)).toBe(true);
    }
    for (const pubDate of [
      "2026-11-28",
      "2026-11-28T10:20Z",
      "2026-13-01T00:00:00Z",
      "2026-11-28T10:20:30",
    ]) {
      expect(isRfc3339(pubDate)).toBe(false);
    }
  });

  test("reports a missing platform and one it does not build", () => {
    const feed = make();
    const { "darwin-aarch64": mac, ...rest } = feed.platforms;
    const problems = check({
      ...feed,
      platforms: { ...rest, "linux-riscv64": mac },
    });
    expect(problems).toContain("latest.json has no darwin-aarch64");
    expect(problems).toContain(
      "linux-riscv64: not a platform this release builds",
    );
  });

  test("rejects two validly signed installers swapped between platforms", () => {
    const feed = make();
    const swapped = {
      ...feed,
      platforms: {
        ...feed.platforms,
        "windows-x86_64": feed.platforms["windows-aarch64"],
        "windows-aarch64": feed.platforms["windows-x86_64"],
      },
    };
    expect(check(swapped)).toEqual([
      "windows-x86_64: fazer.ai.reader_1.2.3_arm64-setup.exe is not the NSIS setup for windows-x86_64",
      "windows-aarch64: fazer.ai.reader_1.2.3_x64-setup.exe is not the NSIS setup for windows-aarch64",
    ]);
  });

  test("rejects a .deb in place of the AppImage", () => {
    const feed = make();
    const deb = {
      ...feed,
      platforms: {
        ...feed.platforms,
        "linux-x86_64": {
          ...feed.platforms["linux-x86_64"],
          url: `${base}fazer.ai.reader_1.2.3_amd64.deb`,
        },
      },
    };
    expect(check(deb)).toEqual([
      "linux-x86_64: fazer.ai.reader_1.2.3_amd64.deb is not the AppImage for linux-x86_64",
    ]);
  });

  test("reports a signature that does not match the published asset", () => {
    const problems = check(make(), () => Buffer.from("another build"));
    expect(problems).toHaveLength(EXPECTED_PLATFORMS.length);
    expect(problems[0]).toContain("signature does not match the data");
  });

  test("reports a URL outside this release and a feed for another version", () => {
    const feed = make();
    const other = `https://github.com/someone/else/releases/download/v${version}/${assetFor["linux-x86_64"]}`;
    const problems = check({
      ...feed,
      version: "1.2.2",
      platforms: {
        ...feed.platforms,
        "linux-x86_64": { ...feed.platforms["linux-x86_64"], url: other },
      },
    });
    expect(problems).toContain("latest.json is for 1.2.2, expected 1.2.3");
    expect(problems.some((p) => p.startsWith("linux-x86_64: URL"))).toBe(true);
  });
});

describe("compareSemver", () => {
  test("orders versions by SemVer precedence", () => {
    const ordered = [
      "1.0.0-alpha",
      "1.0.0-alpha.1",
      "1.0.0-alpha.beta",
      "1.0.0-beta",
      "1.0.0-beta.2",
      "1.0.0-beta.11",
      "1.0.0-rc.1",
      "1.0.0",
      "1.0.1",
      "1.2.0",
      "26.11.1",
      "26.11.2",
      "26.12.0",
      "100.0.0",
    ];
    for (let i = 0; i < ordered.length; i++) {
      for (let j = 0; j < ordered.length; j++) {
        expect(Math.sign(compareSemver(ordered[i], ordered[j]))).toBe(
          Math.sign(i - j),
        );
      }
    }
  });

  test("ignores a leading v and build metadata", () => {
    expect(compareSemver("v0.1.0", "0.1.0+build.5")).toBe(0);
  });

  test("refuses what is not SemVer", () => {
    expect(() => compareSemver("0.1", "0.1.0")).toThrow("not a SemVer");
    expect(() => compareSemver("0.01.0", "0.1.0")).toThrow("not a SemVer");
  });

  test("refuses a zero-padded numeric prerelease identifier", () => {
    expect(() => compareSemver("1.0.0-01", "1.0.0-1")).toThrow("not a SemVer");
    expect(() => compareSemver("1.0.0-1", "1.0.0-rc.007")).toThrow(
      "not a SemVer",
    );
    expect(isSemver("1.0.0-01")).toBe(false);
    expect(isSemver("1.0.0-0")).toBe(true);
    expect(isSemver("1.0.0-0a.01b")).toBe(true);
    expect(isSemver("0.1.0")).toBe(true);
  });
});

test("the manual update page is the fazer.ai reader releases page", () => {
  expect(RELEASES_PAGE_URL).toBe(
    "https://github.com/fazer-ai/reader/releases/latest",
  );
});
