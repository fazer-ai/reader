import type { Lang } from "@/bindings";

/** The languages the app reads, in the order the settings list them. */
export const READING_LANGUAGES: Lang[] = [
  "pt-BR",
  "en-US",
  "en-GB",
  "es",
  "fr",
  "it",
  "hi",
  "ja",
  "zh",
];

/** The first letter of the Kokoro voices of each language (`p` in `pf_dora`). */
const KOKORO_LETTER: Record<Lang, string> = {
  "pt-BR": "p",
  "en-US": "a",
  "en-GB": "b",
  es: "e",
  fr: "f",
  it: "i",
  hi: "h",
  ja: "j",
  zh: "z",
};

/**
 * Whether detection tells two languages apart: American and British
 * English it does not, so one cannot be the second language of the other.
 */
export function detectedApart(a: Lang, b: Lang): boolean {
  return !(a.startsWith("en-") && b.startsWith("en-")) && a !== b;
}

/** Whether `voice` is a Kokoro voice of `lang`. */
export function isKokoroVoiceOf(voice: string, lang: Lang): boolean {
  return new RegExp(`^${KOKORO_LETTER[lang]}[fm]_`).test(voice);
}

/** Interface languages that write language names in lower case. */
const LOWER_CASE_NAMES = new Set([
  "pt",
  "es",
  "fr",
  "it",
  "pl",
  "cs",
  "ru",
  "uk",
  "vi",
]);

/**
 * The name of a language in the interface's language: "Português (Brasil)"
 * for a list, "português (Brasil)" inside a sentence (`capitalize` false).
 */
export function languageName(
  tag: string,
  uiLanguage: string,
  capitalize = true,
): string {
  try {
    const names = new Intl.DisplayNames([uiLanguage, "en"], {
      type: "language",
    });
    const name = names.of(tag);
    if (!name) return tag;
    if (capitalize) {
      return name.charAt(0).toLocaleUpperCase(uiLanguage) + name.slice(1);
    }
    // Inside a sentence, these languages write language names in lower
    // case, though some engines capitalize them.
    const base = uiLanguage.split("-")[0];
    return LOWER_CASE_NAMES.has(base)
      ? name.charAt(0).toLocaleLowerCase(uiLanguage) + name.slice(1)
      : name;
  } catch {
    return tag;
  }
}

/** Names of the Kokoro voices whose id does not spell them plainly. */
const VOICE_NAMES: Record<string, string> = {
  af_aoede: "Aoede",
  bf_isabella: "Isabella",
  ef_dora: "Dora",
  zf_xiaobei: "Xiaobei",
};

/** "pf_dora" → { name: "Dora", gender: "female" }. */
export function voiceParts(voice: string): {
  name: string;
  gender: "female" | "male" | null;
} {
  const parts = voice.split("_");
  const raw = parts.length >= 2 ? parts.slice(1).join("_") : voice;
  const name = VOICE_NAMES[voice] ?? raw.charAt(0).toUpperCase() + raw.slice(1);
  const g = voice.charAt(1);
  return { name, gender: g === "f" ? "female" : g === "m" ? "male" : null };
}
