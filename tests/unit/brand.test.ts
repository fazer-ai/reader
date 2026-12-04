import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { SOURCE_CODE_URL, THIRD_PARTY_LICENSES_URL } from "@/lib/links";

const root = resolve(import.meta.dir, "../..");

const filesUnder = (dir: string): string[] =>
  readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    return statSync(path).isDirectory() ? filesUnder(path) : [path];
  });

const readText = (path: string): string => {
  const bytes = readFileSync(join(root, path));
  // Binary files (icons, fonts, the eSpeak NG dictionaries) are skipped.
  return bytes.includes(0) ? "" : bytes.toString("utf8");
};

describe("brand", () => {
  test("About links point at the fazer.ai reader repository", () => {
    expect(SOURCE_CODE_URL).toBe("https://github.com/fazer-ai/reader");
    expect(THIRD_PARTY_LICENSES_URL).toBe(
      "https://github.com/fazer-ai/reader#third-party-software",
    );
    const readme = readFileSync(join(root, "README.md"), "utf8");
    expect(readme).toContain("\n## Third-party software\n");
  });

  test("no UI source opens the Parrot repository", () => {
    const offenders = filesUnder(join(root, "src"))
      .filter((path) => /\.(tsx?|json)$/.test(path))
      .filter((path) =>
        readFileSync(path, "utf8").includes("github.com/rishiskhare"),
      );
    expect(offenders).toEqual([]);
  });

  test("translations mention Parrot only in the acknowledgments", () => {
    const localesDir = join(root, "src/i18n/locales");
    const leaks: string[] = [];
    const walk = (value: unknown, path: string, locale: string) => {
      if (typeof value === "string") {
        if (
          /parrot/i.test(value) &&
          !path.startsWith("settings.about.acknowledgments.")
        ) {
          leaks.push(`${locale}:${path}`);
        }
      } else if (value && typeof value === "object") {
        for (const [key, child] of Object.entries(value)) {
          walk(child, path ? `${path}.${key}` : key, locale);
        }
      }
    };
    for (const locale of readdirSync(localesDir)) {
      const json = JSON.parse(
        readFileSync(join(localesDir, locale, "translation.json"), "utf8"),
      );
      walk(json, "", locale);
      expect(json.settings.about.licenses.description).toContain("GPL-3.0");
    }
    expect(leaks).toEqual([]);
  });

  test("the name Parrot is left only where it credits or guards against it", () => {
    // The tracked files, from git, so build output and node_modules stay out.
    const tracked = Bun.spawnSync(["git", "ls-files", "-z"], { cwd: root })
      .stdout.toString()
      .split("\0")
      .filter(Boolean);
    // Credits (MIT attribution), the language corpus built from them, and
    // the tests that make sure Parrot's name, feed and key do not come back.
    const allowed = new Set([
      "README.md",
      "RELEASING.md",
      // Parrot's own history, from before the fork.
      "CHANGELOG.md",
      // The acknowledgments section reads the `parrot` translation keys.
      "src/components/settings/about/AboutSettings.tsx",
      "tests/unit/thirdPartyNotices.test.ts",
      // The leak guard's own exceptions, kept by a person, not by this repo.
      ".guarda-permitir",
      "src-tauri/src/language/corpus/en.txt",
      "src-tauri/src/language/corpus/pt.txt",
      "src-tauri/src/updates.rs",
      "src-tauri/src/actions.rs",
      "scripts/licenses/third-party-notices.ts",
      "scripts/release/verify-bundle.ts",
      "tests/unit/appVersion.test.ts",
      "tests/unit/brand.test.ts",
      "tests/unit/brandAssets.test.ts",
    ]);
    const offenders = tracked
      .filter((path) => !allowed.has(path))
      .filter((path) => !path.startsWith("src/i18n/locales/"))
      .filter((path) => !path.startsWith("src-tauri/resources/espeak-ng-data/"))
      .filter((path) => /parrot/i.test(path) || /parrot/i.test(readText(path)));
    expect(offenders).toEqual([]);
  });

  test("the licenses row is written in each language", () => {
    const localesDir = join(root, "src/i18n/locales");
    const read = (locale: string) =>
      JSON.parse(
        readFileSync(join(localesDir, locale, "translation.json"), "utf8"),
      ).settings.about.licenses;
    const english = read("en");
    for (const locale of readdirSync(localesDir).filter((l) => l !== "en")) {
      const row = read(locale);
      expect(row.description, locale).not.toBe(english.description);
      expect(row.button, locale).not.toBe(english.button);
      expect(row.description, locale).toContain("GPL-3.0-or-later");
      expect(row.description, locale).toContain("fazer.ai reader");
    }
  });

  test("the brand is written in lowercase in the translations", () => {
    const localesDir = join(root, "src/i18n/locales");
    for (const locale of readdirSync(localesDir)) {
      const raw = readFileSync(
        join(localesDir, locale, "translation.json"),
        "utf8",
      );
      expect(raw).not.toMatch(/Fazer\.ai|FAZER\.AI|fazer\.ai Reader/);
    }
  });
});
