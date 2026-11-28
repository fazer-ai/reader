// Packs a sources directory into a reproducible .tar: the same files give the
// same bytes on every runner and every rerun. Entries are sorted by name and
// written as plain ustar records with mtime 0, mode 0644, owner and group 0.
// A release asset of source archives is named after what it holds, so a
// rerun with the same sources makes an identical tar, and the uploader can
// keep the asset already in the draft only when its digest matches.
//
// usage: bun scripts/ci/pack-sources.ts <dir> <out.tar>

import {
  closeSync,
  openSync,
  readdirSync,
  readFileSync,
  statSync,
  writeSync,
} from "node:fs";
import { join } from "node:path";

const BLOCK = 512;

function octal(value: number, width: number): string {
  return `${value.toString(8).padStart(width - 1, "0")}\0`;
}

/** One ustar header for a regular file. */
export function header(name: string, size: number): Buffer {
  const nameBytes = Buffer.from(name, "utf8");
  if (nameBytes.length > 100) {
    throw new Error(`${name}: file names longer than 100 bytes are not packed`);
  }
  const h = Buffer.alloc(BLOCK, 0);
  nameBytes.copy(h, 0);
  h.write(octal(0o644, 8), 100, "ascii"); // mode
  h.write(octal(0, 8), 108, "ascii"); // uid
  h.write(octal(0, 8), 116, "ascii"); // gid
  h.write(octal(size, 12), 124, "ascii"); // size
  h.write(octal(0, 12), 136, "ascii"); // mtime
  h.fill(" ", 148, 156); // checksum placeholder
  h.write("0", 156, "ascii"); // regular file
  h.write("ustar\0", 257, "ascii");
  h.write("00", 263, "ascii");
  let sum = 0;
  for (const byte of h) sum += byte;
  h.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148, "ascii");
  return h;
}

export function packSources(dir: string, out: string) {
  const names = readdirSync(dir)
    .filter((n) => statSync(join(dir, n)).isFile())
    .sort();
  const fd = openSync(out, "w");
  try {
    for (const name of names) {
      const data = readFileSync(join(dir, name));
      writeSync(fd, header(name, data.length));
      writeSync(fd, data);
      const pad = (BLOCK - (data.length % BLOCK)) % BLOCK;
      if (pad > 0) writeSync(fd, Buffer.alloc(pad, 0));
    }
    writeSync(fd, Buffer.alloc(BLOCK * 2, 0));
  } finally {
    closeSync(fd);
  }
  return names;
}

if (import.meta.main) {
  const [dir, out] = process.argv.slice(2);
  if (!dir || !out) throw new Error("usage: pack-sources.ts <dir> <out.tar>");
  const names = packSources(dir, out);
  console.log(`${out}: ${names.length} files`);
}
