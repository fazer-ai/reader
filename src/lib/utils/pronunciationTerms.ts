import type { PronunciationRule } from "@/bindings";

/** The fields of a rule the duplicate check looks at. */
export interface TermDraft {
  term: string;
  caseSensitive: boolean;
}

/**
 * Rust's `char::is_whitespace` (the Unicode White_Space property), which the
 * backend trims and collapses. JavaScript's `trim` and `\s` differ: they
 * treat U+FEFF as whitespace and miss U+0085.
 */
const WHITESPACE =
  "\\u0009-\\u000D\\u0020\\u0085\\u00A0\\u1680\\u2000-\\u200A\\u2028\\u2029\\u202F\\u205F\\u3000";
const EDGES = new RegExp(`^[${WHITESPACE}]+|[${WHITESPACE}]+$`, "g");
const RUNS = new RegExp(`[${WHITESPACE}]+`, "g");

/** `term` trimmed like the backend's `str::trim`. */
export const trimTerm = (term: string): string => term.replace(EDGES, "");

/**
 * Canonical form of a term, mirroring `TermKey` in
 * src-tauri/src/pronunciation.rs: NFC, curly quotes folded to straight ones,
 * whitespace runs as one space, and per-character case folding.
 */
export const canonicalTerm = (term: string, caseSensitive: boolean): string => {
  const canonical = trimTerm(term)
    .normalize("NFC")
    .replace(/[\u2018\u2019\u201B\u02BC\u2032]/g, "'")
    .replace(/[\u201C-\u201F\u2033]/g, '"')
    .replace(/\u2026/g, "...")
    .replace(RUNS, " ");
  if (caseSensitive) return canonical;
  return Array.from(canonical)
    .map((c) => c.toLowerCase())
    .join("")
    .replace(/\u03C2/g, "\u03C3");
};

/** Mirrors the duplicate check in src-tauri/src/pronunciation.rs. */
export const isDuplicate = (
  rules: PronunciationRule[],
  draft: TermDraft,
  editingId: string | null,
): boolean => {
  const exact = canonicalTerm(draft.term, true);
  const folded = canonicalTerm(draft.term, false);
  return rules.some((other) => {
    if (other.id === editingId) return false;
    if (canonicalTerm(other.term, true) === exact) return true;
    const eitherIgnoresCase = !other.case_sensitive || !draft.caseSensitive;
    return eitherIgnoresCase && canonicalTerm(other.term, false) === folded;
  });
};
