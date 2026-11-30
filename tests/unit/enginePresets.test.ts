import { describe, expect, test } from "bun:test";
import {
  emptyForm,
  validateForm as validateEngine,
} from "../../src/components/settings/models/remoteEngineForm";
import {
  applyEnginePreset,
  ENGINE_PRESETS,
  matchEnginePreset,
  presetForLanguage,
} from "../../src/components/settings/models/remoteEnginePresets";
import {
  formFromSettings,
  type KeyDraft,
  originOf,
  validateForm as validatePreprocess,
} from "../../src/components/settings/preprocess/preprocessForm";
import {
  applyPreprocessPreset,
  matchPreprocessPreset,
  PREPROCESS_PRESETS,
} from "../../src/components/settings/preprocess/preprocessPresets";

const noMovingTarget = (url: string) => {
  const parsed = new URL(url);
  expect(["http:", "https:"]).toContain(parsed.protocol);
  // A preset that talks to a server on this computer stays on loopback.
  if (parsed.protocol === "http:") {
    expect(["127.0.0.1", "localhost"]).toContain(parsed.hostname);
  }
};

describe("speech server presets", () => {
  // OpenAI's speech models are shut down on 2027-01-06 (retiredModels.ts),
  // so the catalog does not send new users to them.
  test("cover AssemblyAI and the common local servers", () => {
    expect(ENGINE_PRESETS.map((p) => p.id)).toEqual([
      "assemblyai",
      "kokoro-fastapi",
      "speaches",
    ]);
  });

  test("each one fills a form the app accepts, given a key when it needs one", () => {
    for (const preset of ENGINE_PRESETS) {
      noMovingTarget(preset.baseUrl);
      expect(preset.voices).toContain(preset.voice);
      const form = applyEnginePreset(emptyForm(), preset);
      const key = preset.needsKey ? "sk-test" : "";
      expect(validateEngine(form, null, "replace", key)).toBeNull();
    }
  });

  // Checked on 2026-11-29: OpenAI-compatible route, 5,000 characters per
  // request (the app sends 260 to 360), PCM at 24 kHz, US$ 15 per million
  // characters, and a Brazilian Portuguese voice.
  test("AssemblyAI reads Brazilian Portuguese as 24 kHz PCM", () => {
    const assemblyai = ENGINE_PRESETS.find((p) => p.id === "assemblyai")!;
    expect(assemblyai).toMatchObject({
      baseUrl: "https://tts.us.assemblyai.com/v1/openai",
      model: "assemblyai-tts-1",
      voice: "aai-nelson",
      responseFormat: "pcm",
      pcmSampleRate: 24000,
      needsKey: true,
    });
  });

  // AssemblyAI refuses any speed other than 1: the request leaves it out,
  // so a read at another speed is read at normal speed instead of failing.
  test("AssemblyAI is never sent a speed", () => {
    const assemblyai = ENGINE_PRESETS.find((p) => p.id === "assemblyai")!;
    const form = applyEnginePreset(emptyForm(), assemblyai);
    expect(JSON.parse(form.extraJson)).toEqual({ speed: null });
  });

  // Instructions and extra fields belong to the server they were written
  // for: another server may reject them.
  test("picking a service drops the instructions and extra fields", () => {
    const before = {
      ...applyEnginePreset(emptyForm(), ENGINE_PRESETS[0]),
      instructions: "Fale devagar.",
      timeoutSecs: "45",
      extraJson: '{"speed": "fast"}',
    };
    const moved = applyEnginePreset(before, ENGINE_PRESETS[1]);
    expect(moved.instructions).toBe("");
    expect(moved.extraJson).toBe("");
    expect(moved.timeoutSecs).toBe("45");
    // Also when the address was already typed by hand: the fields were
    // written for whatever server came before.
    const typed = applyEnginePreset(
      {
        ...before,
        baseUrl: ENGINE_PRESETS[1].baseUrl,
        extraJson: '{"lang_code": "pt"}',
      },
      ENGINE_PRESETS[1],
    );
    expect(typed.extraJson).toBe("");
  });

  // Speaches' Kokoro phonemizer fails on Chinese (speaches-ai/speaches#647).
  test("Speaches offers no voice its phonemizer rejects", () => {
    const speaches = ENGINE_PRESETS.find((p) => p.id === "speaches")!;
    expect(speaches.voices.filter((v) => /^[zj][fm]_/.test(v))).toEqual([]);
  });

  // The server is what the preset stands for: picking another model or
  // voice on it is still that service, another address is custom.
  test("a form is recognized by its server address", () => {
    for (const preset of ENGINE_PRESETS) {
      const form = applyEnginePreset(emptyForm(), preset);
      expect(matchEnginePreset(form)?.id).toBe(preset.id);
      expect(
        matchEnginePreset({ ...form, baseUrl: ` ${form.baseUrl}/ ` })?.id,
      ).toBe(preset.id);
      expect(matchEnginePreset({ ...form, model: "other" })?.id).toBe(
        preset.id,
      );
      expect(
        matchEnginePreset({ ...form, baseUrl: "https://tts.example.com/v1" }),
      ).toBeNull();
    }
    expect(matchEnginePreset(emptyForm())).toBeNull();
  });
});

describe("preprocessing presets", () => {
  const blank = formFromSettings({} as never);
  const draft = (value: string, baseUrl: string): KeyDraft => ({
    mode: "replace",
    value,
    origin: originOf(baseUrl),
  });

  test("cover OpenAI, OpenRouter, Ollama and LM Studio", () => {
    expect(PREPROCESS_PRESETS.map((p) => p.id)).toEqual([
      "openai",
      "openrouter",
      "ollama",
      "lmstudio",
    ]);
  });

  test("each one fills a form the app accepts, given a key when it needs one", () => {
    for (const preset of PREPROCESS_PRESETS) {
      noMovingTarget(preset.baseUrl);
      const form = applyPreprocessPreset({ ...blank, enabled: true }, preset);
      const key = preset.needsKey ? "sk-test" : "";
      expect(
        validatePreprocess(form, null, draft(key, form.baseUrl)),
      ).toBeNull();
    }
  });

  test("the local servers use their default ports and need no key", () => {
    const byId = Object.fromEntries(PREPROCESS_PRESETS.map((p) => [p.id, p]));
    expect(byId.ollama).toMatchObject({
      baseUrl: "http://127.0.0.1:11434/v1",
      needsKey: false,
    });
    expect(byId.lmstudio).toMatchObject({
      baseUrl: "http://127.0.0.1:1234/v1",
      needsKey: false,
    });
  });

  test("applying keeps the prompt, the timeout and whether it is on", () => {
    const before = {
      ...blank,
      enabled: false,
      systemPrompt: "Meu prompt",
      timeoutMs: "12000",
    };
    const after = applyPreprocessPreset(before, PREPROCESS_PRESETS[2]);
    expect(after.enabled).toBe(false);
    expect(after.systemPrompt).toBe("Meu prompt");
    expect(after.timeoutMs).toBe("12000");
  });

  test("a form is recognized by its server address", () => {
    for (const preset of PREPROCESS_PRESETS) {
      const form = applyPreprocessPreset(blank, preset);
      expect(matchPreprocessPreset(form)?.id).toBe(preset.id);
      expect(matchPreprocessPreset({ ...form, model: "other" })?.id).toBe(
        preset.id,
      );
      expect(
        matchPreprocessPreset({
          ...form,
          baseUrl: "https://llm.example.com/v1",
        }),
      ).toBeNull();
    }
    expect(matchPreprocessPreset(blank)).toBeNull();
  });

  test("OpenAI turns reasoning off, so a passage comes back fast", () => {
    const openai = PREPROCESS_PRESETS.find((p) => p.id === "openai")!;
    expect(openai.baseUrl).toBe("https://api.openai.com/v1");
    expect(JSON.parse(openai.extraParams)).toEqual({
      reasoning_effort: "none",
    });
  });
});

describe("presets follow the main reading language", () => {
  test("a Kokoro server starts with a voice of the main language", () => {
    const kokoro = ENGINE_PRESETS.find((p) => p.id === "kokoro-fastapi")!;
    expect(presetForLanguage(kokoro, "pt-BR").voice).toBe("pf_dora");
    expect(presetForLanguage(kokoro, "en-US").voice).toBe("af_heart");
    expect(presetForLanguage(kokoro, "fr").voice).toBe("ff_siwis");
    // Speaches lists no Japanese voice: its default stays.
    const speaches = ENGINE_PRESETS.find((p) => p.id === "speaches")!;
    expect(presetForLanguage(speaches, "ja").voice).toBe(speaches.voice);
    // A service with voices of its own keeps its default.
    const aai = ENGINE_PRESETS.find((p) => p.id === "assemblyai")!;
    expect(presetForLanguage(aai, "en-US").voice).toBe("aai-nelson");
  });
});
