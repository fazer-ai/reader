import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  formatShutdown,
  OPENAI_RETIRED,
  OPENAI_SHUTDOWN,
  retiredModel,
  withShutdownDate,
  retirementNotice,
} from "../../src/components/settings/models/retiredModels";
import { ENGINE_PRESETS } from "../../src/components/settings/models/remoteEnginePresets";
import { readError } from "../../src/lib/ttsErrors";

const day = (iso: string) => new Date(`${iso}T12:00:00Z`);

describe("retired speech models", () => {
  test("OpenAI's speech models are shut down on 2027-01-06", () => {
    for (const model of [
      "tts-1",
      "tts-1-hd",
      "gpt-4o-mini-tts",
      "gpt-4o-mini-tts-2025-03-20",
      "gpt-4o-mini-tts-2025-12-15",
    ]) {
      expect(retiredModel("https://api.openai.com/v1", model)).toEqual({
        model,
        shutdown: "2027-01-06",
      });
    }
    expect(
      retiredModel(" https://API.openai.com/v1/ ", " GPT-4o-mini-TTS "),
    ).not.toBeNull();
  });

  test("other servers and models are not", () => {
    expect(retiredModel("http://127.0.0.1:8880/v1", "tts-1")).toBeNull();
    expect(
      retiredModel("https://api.openai.com.evil.example/v1", "tts-1"),
    ).toBeNull();
    expect(retiredModel("https://api.openai.com/v1", "kokoro")).toBeNull();
    expect(retiredModel("not a url", "tts-1")).toBeNull();
  });

  test("only the HTTPS API counts", () => {
    expect(retiredModel("http://api.openai.com/v1", "tts-1")).toBeNull();
    expect(retiredModel("https://api.openai.com:8443/v1", "tts-1")).toBeNull();
    expect(retiredModel("https://api.openai.com/v1/v1", "tts-1")).toBeNull();
    expect(retiredModel("https://api.openai.com/", "tts-1")).toBeNull();
    expect(retiredModel("https://api.openai.com/v1//", "tts-1")).toBeNull();
    expect(
      retiredModel("https://api.openai.com:443/v1", "tts-1"),
    ).not.toBeNull();
  });

  test("the list is the same one the backend uses", () => {
    const rust = readFileSync(
      new URL(
        "../../src-tauri/src/model_families/retired_models.rs",
        import.meta.url,
      ),
      "utf8",
    );
    const list = /const OPENAI_RETIRED: &\[&str\] = &\[([^\]]*)\]/.exec(
      rust,
    )![1];
    expect([...list.matchAll(/"([^"]+)"/g)].map((m) => m[1])).toEqual(
      OPENAI_RETIRED,
    );
    const [, y, m, d] = /from_ymd_opt\((\d+), (\d+), (\d+)\)/.exec(rust)!;
    expect(OPENAI_SHUTDOWN).toBe(
      `${y}-${m.padStart(2, "0")}-${d.padStart(2, "0")}`,
    );
  });

  test("the settings warn before the date and say it stopped after", () => {
    const retired = retiredModel("https://api.openai.com/v1", "tts-1")!;
    expect(retirementNotice(retired, day("2026-11-29"))).toBe("upcoming");
    expect(retirementNotice(retired, day("2027-01-05"))).toBe("upcoming");
    expect(retirementNotice(retired, day("2027-01-06"))).toBe("past");
  });

  test("the date is written out in the app language, as the UTC day", () => {
    expect(formatShutdown("2027-01-06", "en")).toBe("January 6, 2027");
    expect(formatShutdown("2027-01-06", "pt")).toBe("6 de janeiro de 2027");
  });

  test("a settings error carries the date written out", () => {
    expect(
      withShutdownDate({ model: "tts-1", date: "2027-01-06" }, "en"),
    ).toEqual({ model: "tts-1", date: "January 6, 2027" });
    expect(withShutdownDate({ status: "500" }, "en")).toEqual({
      status: "500",
    });
  });

  test("no ready-made service uses a retired model", () => {
    for (const preset of ENGINE_PRESETS) {
      expect(retiredModel(preset.baseUrl, preset.model)).toBeNull();
    }
  });
});

describe("read errors", () => {
  test("a shut-down model becomes a plain sentence", () => {
    expect(readError("model-retired:gpt-4o-mini-tts:2027-01-06")).toEqual({
      key: "errors.modelRetired",
      params: { model: "gpt-4o-mini-tts", date: "2027-01-06" },
    });
  });

  test("the read path's own prefix does not hide it", () => {
    expect(
      readError("TTS synthesis failed: model-retired:tts-1:2027-01-06"),
    ).toEqual({
      key: "errors.modelRetired",
      params: { model: "tts-1", date: "2027-01-06" },
    });
  });

  test("only a known model and its own date are explained", () => {
    expect(readError("model-retired:made-up:2099-99-99")).toBeNull();
    expect(readError("model-retired:tts-1:2027-01-07")).toBeNull();
    expect(readError("model-retired:vendor:voice:2027-01-06")).toBeNull();
    expect(readError("oops model-retired:tts-1:2027-01-06")).toBeNull();
  });

  test("other errors are shown as they come", () => {
    expect(readError("speech endpoint returned 500")).toBeNull();
    expect(readError("model-retired:")).toBeNull();
  });
});
