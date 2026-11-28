/**
 * Rust's `char::is_whitespace` (the Unicode White_Space property), which the
 * backend trims. JavaScript's `trim` differs: it treats U+FEFF as
 * whitespace and misses U+0085. Only the blank-term check uses this: whether
 * two terms are the same is asked to the backend
 * (`pronunciationTermIsDuplicate`), which owns the Unicode rules.
 */
const WHITESPACE =
  "\\u0009-\\u000D\\u0020\\u0085\\u00A0\\u1680\\u2000-\\u200A\\u2028\\u2029\\u202F\\u205F\\u3000";
const EDGES = new RegExp(`^[${WHITESPACE}]+|[${WHITESPACE}]+$`, "g");

/** `term` trimmed like the backend's `str::trim`. */
export const trimTerm = (term: string): string => term.replace(EDGES, "");
