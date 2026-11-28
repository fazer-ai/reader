#!/usr/bin/env node
// Checks updater signatures against the public key in src-tauri/tauri.conf.json,
// the same way tauri-plugin-updater does before it installs an update
// (minisign, Ed25519, prehashed with BLAKE2b-512 for "ED" signatures, plus the
// global signature over the trusted comment).
//
//   node scripts/release/verify-updater.mjs file <file> <file.sig>
//     Exits 0 when <file.sig> is a valid signature of <file>.
//
//   node scripts/release/verify-updater.mjs feed <latest.json> <assets dir> <version> <owner/repo>
//     Exits 0 when latest.json is for <version>, covers every platform in
//     EXPECTED_PLATFORMS, points every URL at the <version> release of
//     <owner/repo>, and every signature verifies against the asset with that
//     name in <assets dir>.
//
// Plain Node with no dependencies, so it runs on any runner without an install.

import { createHash, createPublicKey, verify } from "node:crypto";
import { readFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/** Platforms the release matrix must put in latest.json. */
export const EXPECTED_PLATFORMS = [
  "darwin-aarch64",
  "linux-x86_64",
  "linux-aarch64",
  "windows-x86_64",
  "windows-aarch64",
];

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
  if (feed.version !== version && feed.version !== `v${version}`) {
    problems.push(`latest.json is for ${feed.version}, expected ${version}`);
  }
  const platforms = feed.platforms ?? {};
  for (const platform of EXPECTED_PLATFORMS) {
    if (!platforms[platform]) problems.push(`latest.json has no ${platform}`);
  }
  const urlPrefix = `https://github.com/${repo}/releases/download/v${version}/`;
  for (const [platform, entry] of Object.entries(platforms)) {
    if (typeof entry?.url !== "string" || !entry.url.startsWith(urlPrefix)) {
      problems.push(`${platform}: URL ${entry?.url} is not under ${urlPrefix}`);
      continue;
    }
    const name = decodeURIComponent(entry.url.slice(urlPrefix.length));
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
    "usage: verify-updater.mjs file <file> <file.sig> | feed <latest.json> <assets dir> <version> <owner/repo>",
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
