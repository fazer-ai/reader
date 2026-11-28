import { describe, expect, test } from "bun:test";
import type { PronunciationRule } from "@/bindings";
import {
  canonicalTerm,
  isDuplicate,
  trimTerm,
} from "@/lib/utils/pronunciationTerms";

const rule = (term: string, case_sensitive = false): PronunciationRule => ({
  id: term,
  term,
  replacement: "x",
  case_sensitive,
  enabled: true,
});

describe("pronunciation terms follow the backend's whitespace", () => {
  test("U+FEFF is not whitespace: it is neither trimmed nor collapsed", () => {
    expect(trimTerm("﻿A﻿")).toBe("﻿A﻿");
    expect(canonicalTerm("A﻿B", true)).toBe("A﻿B");
    expect(
      isDuplicate([rule("A B")], { term: "A﻿B", caseSensitive: false }, null),
    ).toBe(false);
  });

  test("whitespace Rust trims and collapses still is", () => {
    expect(trimTerm("\u0085 A　")).toBe("A");
    expect(canonicalTerm("A  B", true)).toBe("A B");
    expect(
      isDuplicate(
        [rule("A B")],
        { term: " a\u0085b ", caseSensitive: false },
        null,
      ),
    ).toBe(true);
  });

  test("a blank term is only whitespace", () => {
    expect(trimTerm(" \t\n")).toBe("");
    expect(trimTerm("﻿")).toBe("﻿");
  });
});
