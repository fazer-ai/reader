import { describe, expect, test } from "bun:test";
import {
  buildManifest,
  checkRelease,
  isManifest,
  type Manifest,
} from "../../scripts/release/release-manifest";

const GPL =
  "fazer-ai-reader_1.0.0_x86_64-unknown-linux-gnu_gpl-sources-aaaaaaaaaaaa.tar";
const APPIMAGE =
  "fazer-ai-reader_1.0.0_x86_64-unknown-linux-gnu_appimage-sources-bbbbbbbbbbbb.tar";
const MANIFEST = "fazer-ai-reader_1.0.0_x86_64-unknown-linux-gnu_sources.json";

const linux: Manifest = buildManifest(
  [
    "/t/bundle/deb/fazer.ai reader_1.0.0_amd64.deb",
    "/t/bundle/appimage/fazer.ai reader_1.0.0_amd64.AppImage",
  ],
  GPL,
  APPIMAGE,
);

const asset = (name: string, state = "uploaded") => ({ name, state });
const complete = [
  asset("fazer.ai.reader_1.0.0_amd64.deb"),
  asset("fazer.ai.reader_1.0.0_amd64.AppImage"),
  asset(GPL),
  asset(APPIMAGE),
  asset(MANIFEST),
];

describe("release manifest", () => {
  test("maps each installer, by its asset name, to the sources it points at", () => {
    expect(linux).toEqual({
      installers: {
        "fazer.ai.reader_1.0.0_amd64.deb": [GPL],
        "fazer.ai.reader_1.0.0_amd64.AppImage": [GPL, APPIMAGE],
      },
    });
    expect(isManifest(MANIFEST)).toBe(true);
    expect(isManifest(GPL)).toBe(false);
  });

  test("a complete draft passes", () => {
    expect(checkRelease(complete, [linux])).toEqual([]);
  });

  test("an installer whose source is missing or half uploaded fails", () => {
    expect(
      checkRelease(
        complete.filter((a) => a.name !== APPIMAGE),
        [linux],
      ),
    ).toEqual([
      `fazer.ai.reader_1.0.0_amd64.AppImage points at ${APPIMAGE}, which is not in the release`,
    ]);
    expect(
      checkRelease(
        complete.map((a) => (a.name === GPL ? asset(GPL, "starter") : a)),
        [linux],
      ),
    ).toHaveLength(2);
  });

  test("an installer no manifest describes fails", () => {
    expect(
      checkRelease(
        [...complete, asset("fazer.ai.reader_1.0.0_x64-setup.exe")],
        [linux],
      ),
    ).toEqual([
      "fazer.ai.reader_1.0.0_x64-setup.exe is not in any sources manifest",
    ]);
  });

  test("a manifest naming an installer the draft lacks fails", () => {
    expect(
      checkRelease(
        complete.filter((a) => !a.name.endsWith(".deb")),
        [linux],
      ),
    ).toEqual([
      "fazer.ai.reader_1.0.0_amd64.deb is in a sources manifest but not in the release",
    ]);
  });

  test("a draft with no manifest at all fails", () => {
    expect(checkRelease([asset(GPL)], [])).toEqual([
      "the release has no sources manifest",
    ]);
  });

  test("signatures and latest.json are not installers", () => {
    expect(
      checkRelease(
        [
          ...complete,
          asset("fazer.ai.reader_1.0.0_amd64.AppImage.sig"),
          asset("latest.json"),
        ],
        [linux],
      ),
    ).toEqual([]);
  });
});
