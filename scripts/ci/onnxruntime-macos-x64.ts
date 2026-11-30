// Puts Microsoft's ONNX Runtime for Intel Macs where the x86_64-apple-darwin
// build links and bundles it. ort-sys 2.0.0-rc.11 has no prebuilt ONNX
// Runtime for that target, and Microsoft's GitHub releases are gone, so the
// library comes from its NuGet package (Microsoft.ML.OnnxRuntime), pinned
// with its SHA-256 in onnxruntime-macos-x64.json.
//
// The directory gets libonnxruntime.dylib, which ort-sys links against
// (ORT_LIB_LOCATION, ORT_PREFER_DYNAMIC_LINK=1), and the same file under its
// install name, libonnxruntime.<version>.dylib, which tauri.macos-x64.conf.json
// puts in Contents/Frameworks.
//
// usage: bun scripts/ci/onnxruntime-macos-x64.ts <out-dir>

import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

export interface OnnxRuntimePin {
  version: string;
  url: string;
  sha256: string;
  member: string;
  installName: string;
  minimumMacos: string;
}

export class OnnxRuntimeError extends Error {}

export const pinPath = resolve(import.meta.dir, "onnxruntime-macos-x64.json");

export const readPin = (path = pinPath): OnnxRuntimePin =>
  JSON.parse(readFileSync(path, "utf8"));

/** The file names the build needs: the one ort-sys links against, and the
 *  one the app finds at run time (the library's install name). */
export function libraryNames(pin: OnnxRuntimePin): {
  link: string;
  bundled: string;
} {
  const bundled = pin.installName.replace(/^@rpath\//, "");
  if (bundled === pin.installName || bundled.includes("/")) {
    throw new OnnxRuntimeError(
      `install name ${pin.installName} is not @rpath/<file>`,
    );
  }
  return { link: "libonnxruntime.dylib", bundled };
}

/** The package bytes are the pinned ones. */
export function checkPackage(bytes: Uint8Array, pin: OnnxRuntimePin) {
  const digest = createHash("sha256").update(bytes).digest("hex");
  if (digest !== pin.sha256) {
    throw new OnnxRuntimeError(
      `${pin.url} has SHA-256 ${digest}, pinned ${pin.sha256}`,
    );
  }
}

function run(cmd: string[]): string {
  const result = Bun.spawnSync(cmd, { stdout: "pipe", stderr: "pipe" });
  if (result.exitCode !== 0) {
    throw new OnnxRuntimeError(
      `${cmd.join(" ")} failed: ${result.stderr.toString()}`,
    );
  }
  return result.stdout.toString();
}

export async function prepare(outDir: string, pin = readPin()) {
  const response = await fetch(pin.url);
  if (!response.ok) {
    throw new OnnxRuntimeError(`${pin.url} answered ${response.status}`);
  }
  const bytes = new Uint8Array(await response.arrayBuffer());
  checkPackage(bytes, pin);
  mkdirSync(outDir, { recursive: true });
  const nupkg = join(outDir, "onnxruntime.nupkg");
  writeFileSync(nupkg, bytes);
  const { link, bundled } = libraryNames(pin);
  const library = Bun.spawnSync(["unzip", "-p", nupkg, pin.member], {
    stdout: "pipe",
    stderr: "pipe",
  });
  if (library.exitCode !== 0 || library.stdout.length === 0) {
    throw new OnnxRuntimeError(`${pin.member} is not in ${pin.url}`);
  }
  writeFileSync(join(outDir, link), library.stdout);
  writeFileSync(join(outDir, bundled), library.stdout);
  // The library is what the pin says: x86_64, under that install name.
  const archs = run(["lipo", "-archs", join(outDir, bundled)]).trim();
  if (archs !== "x86_64") {
    throw new OnnxRuntimeError(`${pin.member} is ${archs}, not x86_64`);
  }
  const id = run(["otool", "-D", join(outDir, bundled)])
    .trim()
    .split("\n")
    .pop();
  if (id !== pin.installName) {
    throw new OnnxRuntimeError(
      `${pin.member} has install name ${id}, pinned ${pin.installName}`,
    );
  }
  console.log(
    `ONNX Runtime ${pin.version} for x86_64-apple-darwin in ${outDir} (${link}, ${bundled})`,
  );
}

if (import.meta.main) {
  const out = process.argv[2];
  if (!out)
    throw new OnnxRuntimeError("usage: onnxruntime-macos-x64.ts <out-dir>");
  await prepare(resolve(out));
}
