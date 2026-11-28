import { describe, expect, test } from "bun:test";
import { trimTerm } from "@/lib/utils/pronunciationTerms";

describe("pronunciation terms are trimmed like the backend", () => {
  test("U+FEFF is not whitespace", () => {
    expect(trimTerm("﻿A﻿")).toBe("﻿A﻿");
    expect(trimTerm("﻿")).toBe("﻿");
  });

  test("whitespace Rust trims still is trimmed", () => {
    expect(trimTerm("\u0085 A　")).toBe("A");
    expect(trimTerm(" \t\n")).toBe("");
  });
});
