import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "../..");

// Without a Developer ID the bundle is still sealed, ad hoc: an unsealed one
// is "damaged" for Gatekeeper once downloaded. APPLE_SIGNING_IDENTITY, set
// by the build when the certificate exists, takes precedence over this.
test("the macOS bundle is signed ad hoc when there is no Developer ID", () => {
  const conf = JSON.parse(
    readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8"),
  );
  expect(conf.bundle.macOS.signingIdentity).toBe("-");
});
