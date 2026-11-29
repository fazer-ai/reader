import { afterEach, describe, expect, test } from "bun:test";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
  appImageInventory,
  checkAppImage,
  classify,
  NOTICES_DIR,
  parseDpkgSearch,
  writeAppImageNotices,
  type RunAll,
} from "../../scripts/ci/gpl/appimage";
import { ProvenanceError } from "../../scripts/ci/gpl/lib";

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true });
});
const tempDir = () => {
  const dir = mkdtempSync(join(tmpdir(), "appimage-"));
  dirs.push(dir);
  return dir;
};
const put = (path: string, data: string | Buffer = "") => {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, data);
};
const elf = Buffer.concat([
  Buffer.from([0x7f, 0x45, 0x4c, 0x46]),
  Buffer.from("x"),
]);

const ASSET =
  "https://github.com/fazer-ai/reader/releases/download/v1.0.0/fazer-ai-reader_1.0.0_x86_64-unknown-linux-gnu_appimage-sources.tar";

/** An AppDir laid out the way linuxdeploy leaves it for the app. */
function appDir() {
  const dir = join(tempDir(), "squashfs-root");
  put(join(dir, "AppRun"), "#!/bin/bash\n");
  put(join(dir, "AppRun.wrapped"), elf);
  put(join(dir, "apprun-hooks/linuxdeploy-plugin-gtk.sh"), "export X=1\n");
  put(join(dir, "fazer.ai reader.desktop"), "[Desktop Entry]\n");
  put(join(dir, "usr/bin/fazer-ai-reader"), elf);
  put(join(dir, "usr/lib/fazer.ai reader/resources/espeak-ng/espeak-ng"), elf);
  put(join(dir, "usr/lib/libgstreamer-1.0.so.0"), elf);
  put(join(dir, "usr/lib/gstreamer-1.0/libgstplayback.so"), elf);
  put(join(dir, "usr/lib/libwebkit2gtk-4.1.so.0"), elf);
  put(join(dir, "usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"), "cache");
  put(join(dir, "usr/share/doc/libgstreamer1.0-0/copyright"), "copied");
  return dir;
}

/** A system root with the copyright files and the common licenses. */
function sysRoot() {
  const root = tempDir();
  for (const pkg of [
    "libgstreamer1.0-0",
    "gstreamer1.0-plugins-base",
    "libwebkit2gtk-4.1-0",
  ]) {
    put(join(root, "usr/share/doc", pkg, "copyright"), `copyright of ${pkg}`);
  }
  put(join(root, "usr/share/common-licenses/LGPL-2.1"), "LGPL text");
  put(join(root, "usr/share/common-licenses/GPL-2"), "GPL text");
  return root;
}

const archive = (name: string) => `${name} archive`;
const sha256 = (s: string) => createHash("sha256").update(s).digest("hex");
const uris = (source: string, version: string) =>
  [`${source}_${version}.dsc`, `${source}_${version}.orig.tar.xz`]
    .map(
      (f) =>
        `'http://archive.ubuntu.com/ubuntu/pool/main/x/${source}/${f}' ${f} 10 SHA256:${sha256(archive(f))}`,
    )
    .join("\n");

const packages: Record<string, [string, string]> = {
  "libgstreamer1.0-0": ["gstreamer1.0", "1.24.2-1ubuntu0.1"],
  "gstreamer1.0-plugins-base": ["gst-plugins-base1.0", "1.24.2-1ubuntu0.2"],
  "libwebkit2gtk-4.1-0": ["webkit2gtk", "2.44.0-2"],
};

const fakeRun =
  (dpkgS: string): RunAll =>
  (cmd) => {
    if (cmd[0] === "dpkg" && cmd[1] === "-S") return { code: 1, out: dpkgS };
    if (cmd[0] === "dpkg-query") {
      const [source, version] = packages[cmd.at(-1)!];
      return {
        code: 0,
        out: `${source}\t${version}\t${version}\t${version.split("-")[0]}`,
      };
    }
    if (cmd[0] === "apt-get") {
      const [source, version] = cmd.at(-1)!.split("=");
      return { code: 0, out: uris(source, version) };
    }
    return { code: 1, out: "" };
  };

const dpkgS = [
  "libgstreamer1.0-0:amd64: /usr/lib/x86_64-linux-gnu/libgstreamer-1.0.so.0",
  "gstreamer1.0-plugins-base:amd64: /usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstplayback.so",
  "libwebkit2gtk-4.1-0:amd64: /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.1.so.0",
  "libwebkit2gtk-4.1-dev:amd64: /usr/share/doc/libwebkit2gtk-4.1.so.0-notes",
].join("\n");

describe("AppImage inventory", () => {
  test("classifies the app's own files, linuxdeploy's and the packaged libraries", () => {
    const main = "fazer-ai-reader";
    expect(classify("usr/bin/fazer-ai-reader", main)).toBe("own");
    expect(
      classify("usr/lib/fazer.ai reader/resources/espeak-ng/espeak-ng", main),
    ).toBe("own");
    expect(classify("fazer.ai reader.desktop", main)).toBe("own");
    expect(classify(`${NOTICES_DIR}/LIBRARIES.txt`, main)).toBe("own");
    expect(classify("AppRun.wrapped", main)).toBe("linuxdeploy");
    expect(classify("apprun-hooks/linuxdeploy-plugin-gtk.sh", main)).toBe(
      "linuxdeploy",
    );
    expect(classify("usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache", main)).toBe(
      "generated",
    );
    expect(classify("usr/share/doc/libgstreamer1.0-0/copyright", main)).toBe(
      "generated",
    );
    expect(classify("usr/lib/gstreamer-1.0/libgstplayback.so", main)).toBe(
      "package",
    );
  });

  test("parses dpkg -S output, several owners and architectures included", () => {
    expect(
      parseDpkgSearch(
        "libc6:amd64, libc6-dev:amd64: /usr/lib/x86_64-linux-gnu/libc.so.6\ndiversion by x from: /y\n",
      ),
    ).toEqual([
      {
        packages: ["libc6", "libc6-dev"],
        path: "/usr/lib/x86_64-linux-gnu/libc.so.6",
      },
    ]);
  });

  test("names the package, exact source and copyright of every bundled library", () => {
    const dir = appDir();
    const inv = appImageInventory(
      dir,
      { mainBinary: "fazer-ai-reader", assetUrl: ASSET },
      fakeRun(dpkgS),
    );
    const byPkg = Object.fromEntries(
      inv.provenance.components.map((c) => [c.package, c]),
    );
    expect(Object.keys(byPkg).sort()).toEqual([
      "gstreamer1.0-plugins-base",
      "libgstreamer1.0-0",
      "libwebkit2gtk-4.1-0",
    ]);
    expect(byPkg["gstreamer1.0-plugins-base"].files).toEqual([
      "usr/lib/gstreamer-1.0/libgstplayback.so",
    ]);
    expect(byPkg["libgstreamer1.0-0"].packageVersion).toBe("1.24.2-1ubuntu0.1");
    expect(byPkg["libgstreamer1.0-0"].recipe).toBe(
      "https://launchpad.net/ubuntu/+source/gstreamer1.0/1.24.2-1ubuntu0.1",
    );
    expect(byPkg["libwebkit2gtk-4.1-0"].sources.map((s) => s.file)).toEqual([
      "webkit2gtk_2.44.0-2.dsc",
      "webkit2gtk_2.44.0-2.orig.tar.xz",
    ]);
    expect(inv.assetUrl).toBe(ASSET);
  });

  test("a bundled library no package owns fails, naming it", () => {
    const dir = appDir();
    put(join(dir, "usr/lib/libmystery.so.1"), elf);
    expect(() =>
      appImageInventory(
        dir,
        { mainBinary: "fazer-ai-reader", assetUrl: ASSET },
        fakeRun(dpkgS),
      ),
    ).toThrow(/libmystery\.so\.1/);
  });

  test("writes the notices into the AppDir and the verifier accepts them", () => {
    const dir = appDir();
    const inv = appImageInventory(
      dir,
      { mainBinary: "fazer-ai-reader", assetUrl: ASSET },
      fakeRun(dpkgS),
    );
    writeAppImageNotices(dir, inv, { sysRoot: sysRoot() });
    const notices = join(dir, NOTICES_DIR);
    expect(
      readFileSync(join(notices, "copyright/libgstreamer1.0-0"), "utf8"),
    ).toBe("copyright of libgstreamer1.0-0");
    expect(
      readFileSync(join(notices, "common-licenses/LGPL-2.1"), "utf8"),
    ).toBe("LGPL text");
    for (const f of ["linuxdeploy-LICENSE.txt", "AppImageKit-LICENSE.txt"]) {
      expect(existsSync(join(notices, f))).toBe(true);
    }
    const text = readFileSync(join(notices, "LIBRARIES.txt"), "utf8");
    expect(text).toContain(ASSET);
    expect(text).toContain("gst-plugins-base1.0 1.24.2-1ubuntu0.2");
    expect(text).toContain("usr/lib/gstreamer-1.0/libgstplayback.so");

    const sources = join(
      tempDir(),
      "fazer-ai-reader_1.0.0_x86_64-unknown-linux-gnu_appimage-sources.tar",
    );
    mkdirSync(sources);
    for (const c of inv.provenance.components)
      for (const s of c.sources)
        writeFileSync(join(sources, s.file), archive(s.file));
    expect(() => checkAppImage(dir, sources)).not.toThrow();

    // Each missing piece fails.
    rmSync(join(sources, "webkit2gtk_2.44.0-2.dsc"));
    expect(() => checkAppImage(dir, sources)).toThrow(
      /webkit2gtk_2.44.0-2.dsc/,
    );
    writeFileSync(join(sources, "webkit2gtk_2.44.0-2.dsc"), "other");
    expect(() => checkAppImage(dir, sources)).toThrow(/sha256/);
    writeFileSync(
      join(sources, "webkit2gtk_2.44.0-2.dsc"),
      archive("webkit2gtk_2.44.0-2.dsc"),
    );
    put(join(dir, "usr/lib/libadded-later.so.2"), elf);
    expect(() => checkAppImage(dir, sources)).toThrow(/libadded-later/);
    rmSync(join(dir, "usr/lib/libadded-later.so.2"));
    rmSync(join(notices, "copyright/libwebkit2gtk-4.1-0"));
    expect(() => checkAppImage(dir, sources)).toThrow(/copyright/);
  });

  test("the notices point at the asset of the sources given to the verifier", () => {
    const dir = appDir();
    const inv = appImageInventory(
      dir,
      { mainBinary: "fazer-ai-reader", assetUrl: ASSET },
      fakeRun(dpkgS),
    );
    writeAppImageNotices(dir, inv, { sysRoot: sysRoot() });
    const sources = join(tempDir(), "other-build_appimage-sources.tar");
    mkdirSync(sources);
    for (const c of inv.provenance.components)
      for (const s of c.sources)
        writeFileSync(join(sources, s.file), archive(s.file));
    expect(() => checkAppImage(dir, sources)).toThrow(ProvenanceError);
  });

  test("a package without a copyright file fails", () => {
    const dir = appDir();
    const inv = appImageInventory(
      dir,
      { mainBinary: "fazer-ai-reader", assetUrl: ASSET },
      fakeRun(dpkgS),
    );
    const root = sysRoot();
    rmSync(join(root, "usr/share/doc/libwebkit2gtk-4.1-0"), {
      recursive: true,
    });
    expect(() => writeAppImageNotices(dir, inv, { sysRoot: root })).toThrow(
      /libwebkit2gtk-4.1-0/,
    );
  });
});
