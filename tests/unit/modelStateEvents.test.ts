import { describe, expect, test } from "bun:test";
import {
  createModelStateFilter,
  type ModelStateEvent,
} from "@/lib/utils/modelStateEvents";

const event = (
  event_type: string,
  generation: number,
  attempt = 0,
): ModelStateEvent => ({ event_type, generation, attempt });

describe("model state events", () => {
  test("a retry after a failed load shows Loading again", () => {
    const accept = createModelStateFilter();
    expect(accept(event("unloaded", 5))).toBe(true);
    expect(accept(event("loading_started", 5, 1))).toBe(true);
    expect(accept(event("loading_failed", 5, 1))).toBe(true);
    // Same generation (nothing switched), new attempt.
    expect(accept(event("loading_started", 5, 2))).toBe(true);
    expect(accept(event("loaded", 5, 2))).toBe(true);
  });

  test("a late event of an earlier attempt or generation is dropped", () => {
    const accept = createModelStateFilter();
    expect(accept(event("loading_started", 5, 1))).toBe(true);
    expect(accept(event("loading_failed", 5, 1))).toBe(true);
    expect(accept(event("loading_started", 5, 1))).toBe(false);
    expect(accept(event("loading_started", 5, 2))).toBe(true);
    expect(accept(event("loading_failed", 5, 1))).toBe(false);
    expect(accept(event("unloaded", 5))).toBe(false);
    expect(accept(event("unloaded", 6))).toBe(true);
    expect(accept(event("loaded", 5, 2))).toBe(false);
  });

  test("events outside a load's lifecycle always pass", () => {
    const accept = createModelStateFilter();
    expect(accept(event("loaded", 7, 3))).toBe(true);
    expect(accept(event("models_changed", 1))).toBe(true);
  });
});
