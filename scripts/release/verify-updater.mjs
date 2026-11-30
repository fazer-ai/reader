#!/usr/bin/env node
// Checks updater signatures against the public key in src-tauri/tauri.conf.json,
// the same way tauri-plugin-updater does before it installs an update
// (minisign, Ed25519, prehashed with BLAKE2b-512 for "ED" signatures, plus the
// global signature over the trusted comment).
//
//   node scripts/release/verify-updater.mjs file <file> <file.sig>
//     Exits 0 when <file.sig> is a valid signature of <file>.
//
//   node scripts/release/verify-updater.mjs make <asset names> <sig dir> <version> <owner/repo> [pub_date]
//     Prints latest.json for the release: for each platform in
//     PLATFORM_ASSETS, the one asset in <asset names> (one name per line)
//     that matches it, with the signature from <sig dir>/<asset>.sig.
//     pub_date defaults to now. Passing the one of an existing manifest
//     makes the output byte-comparable with it.
//
//   node scripts/release/verify-updater.mjs semver <version>
//     Exits 0 when <version> is valid SemVer 2.0 (a leading "v" is allowed).
//
//   node scripts/release/verify-updater.mjs newer <candidate> <current>
//     Exits 0 when <candidate> is a greater SemVer version than <current>.
//
//   node scripts/release/verify-updater.mjs feed <latest.json> <assets dir> <version> <owner/repo>
//     Exits 0 when latest.json is for <version>, has exactly the platforms in
//     PLATFORM_ASSETS, points each one at an asset of the <version> release
//     of <owner/repo> built for that OS, architecture and installer type, and
//     every signature verifies against the asset with that name in
//     <assets dir>.
//
// Plain Node with no dependencies, so it runs on any runner without an install.

import { createHash, createPublicKey, verify } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/**
 * The asset each latest.json platform must point at, by OS, architecture and
 * installer type. Updater 2.9.0 asks only for `{os}-{arch}`, so each platform
 * gets one installer: the macOS app archive, the Linux AppImage (a .deb or
 * .rpm install does not update itself, see update_install_mode) and the
 * Windows NSIS setup.
 */
export const PLATFORM_ASSETS = {
  "darwin-aarch64": {
    pattern: /_aarch64\.app\.tar\.gz$/,
    installer: "macOS app archive",
  },
  "darwin-x86_64": {
    pattern: /_x86_64\.app\.tar\.gz$/,
    installer: "macOS app archive",
  },
  "linux-x86_64": { pattern: /_amd64\.AppImage$/, installer: "AppImage" },
  "linux-aarch64": { pattern: /_aarch64\.AppImage$/, installer: "AppImage" },
  "windows-x86_64": { pattern: /_x64-setup\.exe$/, installer: "NSIS setup" },
  "windows-aarch64": {
    pattern: /_arm64-setup\.exe$/,
    installer: "NSIS setup",
  },
};

/** Platforms the release must put in latest.json. */
export const EXPECTED_PLATFORMS = Object.keys(PLATFORM_ASSETS);

const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");

function decodeBase64Text(value, what) {
  const text = Buffer.from(value.trim(), "base64").toString("utf8");
  if (!text.includes("\n")) throw new Error(`${what} is not a minisign file`);
  return text.split(/\r?\n/);
}

function decodeBase64Line(line, length, what) {
  const bytes = Buffer.from((line ?? "").trim(), "base64");
  if (bytes.length !== length) {
    throw new Error(`${what} has ${bytes.length} bytes, expected ${length}`);
  }
  return bytes;
}

/** Parses a public key as tauri.conf.json stores it (base64 of the minisign file). */
export function parsePublicKey(pubkeyBase64) {
  const lines = decodeBase64Text(pubkeyBase64, "public key");
  const raw = decodeBase64Line(lines[1], 42, "public key");
  if (raw.subarray(0, 2).toString() !== "Ed") {
    throw new Error("public key is not an Ed25519 minisign key");
  }
  return {
    keyId: Buffer.from(raw.subarray(2, 10)),
    key: createPublicKey({
      key: Buffer.concat([ED25519_SPKI_PREFIX, raw.subarray(10)]),
      format: "der",
      type: "spki",
    }),
  };
}

/** Hex key id as minisign prints it. */
export function keyIdHex(keyId) {
  return Buffer.from(keyId).reverse().toString("hex").toUpperCase();
}

/**
 * Throws unless `signatureBase64` (the content of a .sig file, as latest.json
 * carries it) is a valid signature of `data` by `pubkeyBase64`.
 */
export function verifySignature(data, signatureBase64, pubkeyBase64) {
  const publicKey = parsePublicKey(pubkeyBase64);
  const lines = decodeBase64Text(signatureBase64, "signature");
  const raw = decodeBase64Line(lines[1], 74, "signature");
  const algorithm = raw.subarray(0, 2).toString();
  if (algorithm !== "ED" && algorithm !== "Ed") {
    throw new Error(`unknown signature algorithm ${algorithm}`);
  }
  const keyId = raw.subarray(2, 10);
  if (!keyId.equals(publicKey.keyId)) {
    throw new Error(
      `signed by key ${keyIdHex(keyId)}, expected ${keyIdHex(publicKey.keyId)}`,
    );
  }
  const signature = raw.subarray(10);
  const message =
    algorithm === "ED" ? createHash("blake2b512").update(data).digest() : data;
  if (!verify(null, message, publicKey.key, signature)) {
    throw new Error("signature does not match the data");
  }
  const prefix = "trusted comment: ";
  if (!lines[2]?.startsWith(prefix)) throw new Error("missing trusted comment");
  const trustedComment = Buffer.from(lines[2].slice(prefix.length), "utf8");
  const globalSignature = decodeBase64Line(lines[3], 64, "global signature");
  if (
    !verify(
      null,
      Buffer.concat([signature, trustedComment]),
      publicKey.key,
      globalSignature,
    )
  ) {
    throw new Error("global signature does not match the trusted comment");
  }
}

/** Returns the problems found in a latest.json, or an empty list. */
export function checkFeed({ feed, version, repo, pubkey, readAsset }) {
  const problems = [];
  if (!isRfc3339(feed.pub_date)) {
    problems.push(`pub_date ${feed.pub_date} is not an RFC 3339 timestamp`);
  }
  if (feed.version !== version && feed.version !== `v${version}`) {
    problems.push(`latest.json is for ${feed.version}, expected ${version}`);
  }
  const platforms = feed.platforms ?? {};
  for (const platform of EXPECTED_PLATFORMS) {
    if (!platforms[platform]) problems.push(`latest.json has no ${platform}`);
  }
  const urlPrefix = `https://github.com/${repo}/releases/download/v${version}/`;
  for (const [platform, entry] of Object.entries(platforms)) {
    const expected = PLATFORM_ASSETS[platform];
    if (!expected) {
      problems.push(`${platform}: not a platform this release builds`);
      continue;
    }
    if (typeof entry?.url !== "string" || !entry.url.startsWith(urlPrefix)) {
      problems.push(`${platform}: URL ${entry?.url} is not under ${urlPrefix}`);
      continue;
    }
    const name = decodeURIComponent(entry.url.slice(urlPrefix.length));
    if (!expected.pattern.test(name)) {
      problems.push(
        `${platform}: ${name} is not the ${expected.installer} for ${platform}`,
      );
      continue;
    }
    let data;
    try {
      data = readAsset(name);
    } catch {
      problems.push(`${platform}: release asset ${name} not found`);
      continue;
    }
    try {
      verifySignature(data, entry.signature ?? "", pubkey);
    } catch (error) {
      problems.push(`${platform}: ${name}: ${error.message}`);
    }
  }
  return problems;
}

/**
 * Builds latest.json from the release's asset names and a function that
 * returns the content of `<asset>.sig`. Throws unless every platform matches
 * exactly one asset that has a signature.
 */
export function makeFeed({
  assetNames,
  readSignature,
  version,
  repo,
  pubDate,
}) {
  if (!isRfc3339(pubDate)) {
    throw new Error(`pub_date ${pubDate} is not an RFC 3339 timestamp`);
  }
  const names = new Set(assetNames);
  const platforms = {};
  const problems = [];
  for (const [platform, expected] of Object.entries(PLATFORM_ASSETS)) {
    const matches = [...names].filter((name) => expected.pattern.test(name));
    if (matches.length !== 1) {
      problems.push(
        `${platform}: expected one ${expected.installer}, found ${matches.length} (${matches.join(", ")})`,
      );
      continue;
    }
    const [name] = matches;
    if (!names.has(`${name}.sig`)) {
      problems.push(`${platform}: ${name} has no ${name}.sig`);
      continue;
    }
    platforms[platform] = {
      signature: readSignature(name).trim(),
      url: `https://github.com/${repo}/releases/download/v${version}/${encodeURIComponent(name)}`,
    };
  }
  if (problems.length > 0) throw new Error(problems.join("\n"));
  return {
    version,
    notes: `https://github.com/${repo}/releases/tag/v${version}`,
    pub_date: pubDate,
    platforms,
  };
}

// SemVer 2.0: numeric identifiers, in the core and in the prerelease, have
// no leading zeros.
const SEMVER_PRERELEASE_ID = "(?:0|[1-9]\\d*|\\d*[A-Za-z-][0-9A-Za-z-]*)";
const SEMVER = new RegExp(
  "^(0|[1-9]\\d*)\\.(0|[1-9]\\d*)\\.(0|[1-9]\\d*)" +
    `(?:-(${SEMVER_PRERELEASE_ID}(?:\\.${SEMVER_PRERELEASE_ID})*))?` +
    "(?:\\+[0-9A-Za-z-]+(?:\\.[0-9A-Za-z-]+)*)?$",
);

/** Whether `version` (a leading "v" is allowed) is a valid SemVer version. */
export function isSemver(version) {
  return SEMVER.test(String(version).replace(/^v/, ""));
}

// RFC 3339 date-time, as tauri-plugin-updater 2.9.0 parses pub_date (the
// time crate's Rfc3339): full date, "T", time with seconds, offset.
const RFC3339 =
  /^(\d{4})-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])[Tt]([01]\d|2[0-3]):([0-5]\d):([0-5]\d)(\.\d+)?([Zz]|[+-]([01]\d|2[0-3]):[0-5]\d)$/;

/** Whether `value` is an RFC 3339 timestamp the updater accepts. */
export function isRfc3339(value) {
  if (typeof value !== "string" || !RFC3339.test(value)) return false;
  const [, year, month, day] = RFC3339.exec(value).map(Number);
  // Rejects days past the end of the month, such as 2026-02-30.
  return new Date(Date.UTC(year, month - 1, day)).getUTCDate() === day;
}

/**
 * Compares two SemVer versions (a leading "v" is allowed) by precedence:
 * negative when a < b, zero when equal, positive when a > b. Build metadata
 * is ignored. Throws on anything that is not SemVer.
 */
export function compareSemver(a, b) {
  const parse = (version) => {
    const match = SEMVER.exec(String(version).replace(/^v/, ""));
    if (!match) throw new Error(`not a SemVer version: ${version}`);
    return {
      core: match.slice(1, 4).map(BigInt),
      pre: match[4] === undefined ? [] : match[4].split("."),
    };
  };
  const x = parse(a);
  const y = parse(b);
  for (let i = 0; i < 3; i++) {
    if (x.core[i] !== y.core[i]) return x.core[i] < y.core[i] ? -1 : 1;
  }
  // A version without a prerelease ranks above any prerelease of it.
  if (x.pre.length === 0 || y.pre.length === 0) {
    return y.pre.length - x.pre.length === 0 ? 0 : x.pre.length === 0 ? 1 : -1;
  }
  const numeric = /^\d+$/;
  for (let i = 0; i < Math.min(x.pre.length, y.pre.length); i++) {
    const [p, q] = [x.pre[i], y.pre[i]];
    if (p === q) continue;
    const [pn, qn] = [numeric.test(p), numeric.test(q)];
    if (pn && qn) return BigInt(p) < BigInt(q) ? -1 : 1;
    if (pn !== qn) return pn ? -1 : 1;
    return p < q ? -1 : 1;
  }
  return Math.sign(x.pre.length - y.pre.length);
}

/** The updater public key configured in src-tauri/tauri.conf.json. */
export function configuredPublicKey() {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
  const config = JSON.parse(
    readFileSync(join(root, "src-tauri", "tauri.conf.json"), "utf8"),
  );
  const pubkey = config?.plugins?.updater?.pubkey;
  if (typeof pubkey !== "string") {
    throw new Error("tauri.conf.json has no plugins.updater.pubkey");
  }
  return pubkey;
}

function main([command, ...args]) {
  const pubkey = configuredPublicKey();
  if (command === "file" && args.length === 2) {
    const [file, sigFile] = args;
    verifySignature(readFileSync(file), readFileSync(sigFile, "utf8"), pubkey);
    console.log(`${basename(file)}: signature verified`);
    return 0;
  }
  if (command === "semver" && args.length === 1) {
    if (isSemver(args[0])) return 0;
    console.error(`not a SemVer version: ${args[0]}`);
    return 1;
  }
  if (command === "newer" && args.length === 2) {
    const [candidate, current] = args;
    if (compareSemver(candidate, current) > 0) {
      console.log(`${candidate} is newer than ${current}`);
      return 0;
    }
    console.error(`${candidate} is not newer than ${current}`);
    return 1;
  }
  if (command === "make" && (args.length === 4 || args.length === 5)) {
    const [namesFile, sigDir, version, repo, pubDate] = args;
    if (!isSemver(version)) throw new Error(`not a SemVer version: ${version}`);
    const assetNames = readFileSync(namesFile, "utf8")
      .split(/\r?\n/)
      .filter(Boolean);
    const feed = makeFeed({
      assetNames,
      readSignature: (name) => {
        const path = join(sigDir, `${basename(name)}.sig`);
        if (!existsSync(path)) throw new Error(`missing ${path}`);
        return readFileSync(path, "utf8");
      },
      version,
      repo,
      pubDate: pubDate ?? new Date().toISOString(),
    });
    console.log(JSON.stringify(feed, null, 2));
    return 0;
  }
  if (command === "feed" && args.length === 4) {
    const [feedFile, assetsDir, version, repo] = args;
    const feed = JSON.parse(readFileSync(feedFile, "utf8"));
    const problems = checkFeed({
      feed,
      version,
      repo,
      pubkey,
      readAsset: (name) => {
        if (name !== basename(name)) throw new Error("not a plain file name");
        return readFileSync(join(assetsDir, name));
      },
    });
    for (const problem of problems) console.error(problem);
    if (problems.length > 0) return 1;
    console.log(
      `latest.json ${version}: ${Object.keys(feed.platforms).length} platforms verified`,
    );
    return 0;
  }
  console.error(
    "usage: verify-updater.mjs file <file> <file.sig> | make <asset names> <sig dir> <version> <owner/repo> [pub_date] | feed <latest.json> <assets dir> <version> <owner/repo> | semver <version> | newer <candidate> <current>",
  );
  return 2;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  try {
    process.exitCode = main(process.argv.slice(2));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
