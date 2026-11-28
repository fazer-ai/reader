import { describe, expect, test } from "bun:test";
import type { PronunciationRule } from "@/bindings";
import table from "./fixtures/pronunciation-term-keys.json";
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

describe("term keys match the table shared with the backend", () => {
  for (const { term, case_sensitive, key } of table.cases) {
    test(`${JSON.stringify(term)} (case-sensitive: ${case_sensitive})`, () => {
      expect(canonicalTerm(term, case_sensitive)).toBe(key);
    });
  }

  test("a space before a combining mark is not collapsed", () => {
    expect(
      isDuplicate(
        [rule("a \u0301b", true)],
        { term: "a  \u0301b", caseSensitive: true },
        null,
      ),
    ).toBe(false);
  });
});
