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
