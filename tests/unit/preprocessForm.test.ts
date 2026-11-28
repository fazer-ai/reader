import { describe, expect, test } from "bun:test";
import {
  apiKeyPayload,
  describeBackendError,
  editPrompt,
  formFromSettings,
  keyAction,
  MAX_TIMEOUT_MS,
  MIN_TIMEOUT_MS,
  type PreprocessFormState,
  promptText,
  restoreDefaultPrompt,
  toSettings,
  validateForm,
  validateTimeout,
} from "../../src/components/settings/preprocess/preprocessForm";

const DEFAULT = "Rewrite the text so it reads well aloud.";

const form = (
  overrides: Partial<PreprocessFormState> = {},
): PreprocessFormState => ({
  enabled: true,
  baseUrl: "http://127.0.0.1:11434/v1",
  model: "qwen3:4b",
  systemPrompt: null,
  timeoutMs: "8000",
  ...overrides,
});

describe("formFromSettings", () => {
  test("fills missing fields with the backend defaults", () => {
    expect(formFromSettings({})).toEqual({
      enabled: false,
      baseUrl: "",
      model: "",
      systemPrompt: null,
      timeoutMs: "8000",
    });
  });

  test("keeps a saved prompt and a null prompt apart", () => {
    expect(formFromSettings({ system_prompt: "mine" }).systemPrompt).toBe(
      "mine",
    );
    expect(formFromSettings({ system_prompt: null }).systemPrompt).toBeNull();
  });
});

describe("API key action", () => {
  test("keep sends null, so the stored key stays", () => {
    const action = keyAction(true, "keep", "");
    expect(action).toEqual({ kind: "keep" });
    expect(apiKeyPayload(action)).toBeNull();
  });

  test("remove sends an empty string", () => {
    const action = keyAction(true, "remove", "ignored");
    expect(action).toEqual({ kind: "remove" });
    expect(apiKeyPayload(action)).toBe("");
  });

  test("change with a typed value sends it trimmed", () => {
    const action = keyAction(true, "replace", "  sk-new  ");
    expect(action).toEqual({ kind: "set", key: "sk-new" });
    expect(apiKeyPayload(action)).toBe("sk-new");
  });

  test("change with nothing typed is missing, never a removal", () => {
    expect(keyAction(true, "replace", "   ")).toEqual({ kind: "missing" });
    expect(validateForm(form(), true, "replace", "  ")?.key).toBe(
      "settings.preprocess.errors.newKeyRequired",
    );
  });

  test("an empty field with no stored key keeps (no key)", () => {
    const action = keyAction(false, "replace", "");
    expect(action).toEqual({ kind: "keep" });
    expect(apiKeyPayload(action)).toBeNull();
  });

  test("remove without a stored key does nothing", () => {
    expect(keyAction(false, "remove", "")).toEqual({ kind: "keep" });
  });
});

describe("timeout validation", () => {
  test("accepts the bounds", () => {
    expect(validateTimeout(String(MIN_TIMEOUT_MS))).toBeNull();
    expect(validateTimeout(String(MAX_TIMEOUT_MS))).toBeNull();
  });

  test.each(["499", "60001", "", "  ", "abc", "1500.5", "-1"])(
    "refuses %p",
    (value) => {
      expect(validateTimeout(value)).toEqual({
        key: "settings.preprocess.errors.invalidTimeout",
        params: { min: "500", max: "60000" },
      });
    },
  );

  test("applies even when the feature is off", () => {
    expect(
      validateForm(
        form({ enabled: false, timeoutMs: "100" }),
        false,
        "replace",
        "",
      )?.key,
    ).toBe("settings.preprocess.errors.invalidTimeout");
  });
});

describe("form validation", () => {
  test("a complete local config passes", () => {
    expect(validateForm(form(), false, "replace", "")).toBeNull();
  });

  test("off skips the endpoint checks", () => {
    expect(
      validateForm(
        form({ enabled: false, baseUrl: "", model: "" }),
        false,
        "replace",
        "",
      ),
    ).toBeNull();
  });

  test("on requires a valid http(s) URL and a model", () => {
    expect(validateForm(form({ baseUrl: " " }), false, "keep", "")?.key).toBe(
      "settings.preprocess.errors.baseUrlRequired",
    );
    expect(
      validateForm(form({ baseUrl: "not a url" }), false, "keep", "")?.key,
    ).toBe("settings.preprocess.errors.invalidUrl");
    expect(
      validateForm(form({ baseUrl: "ftp://x/v1" }), false, "keep", "")?.key,
    ).toBe("settings.preprocess.errors.invalidUrl");
    expect(validateForm(form({ model: "  " }), false, "keep", "")?.key).toBe(
      "settings.preprocess.errors.modelRequired",
    );
  });

  test("a key over plain http is refused outside loopback", () => {
    const remote = form({ baseUrl: "http://llm.example.com/v1" });
    expect(validateForm(remote, false, "replace", "sk")?.key).toBe(
      "settings.preprocess.errors.insecureKey",
    );
    // A stored key that is kept counts too.
    expect(validateForm(remote, true, "keep", "")?.key).toBe(
      "settings.preprocess.errors.insecureKey",
    );
    // Removing it, or having none, is fine.
    expect(validateForm(remote, true, "remove", "")).toBeNull();
    expect(validateForm(remote, false, "replace", "")).toBeNull();
    // Loopback and https are fine.
    expect(validateForm(form(), true, "keep", "")).toBeNull();
    expect(
      validateForm(
        form({ baseUrl: "http://[::1]:11434/v1" }),
        false,
        "replace",
        "sk",
      ),
    ).toBeNull();
    expect(
      validateForm(
        form({ baseUrl: "https://llm.example.com/v1" }),
        true,
        "keep",
        "",
      ),
    ).toBeNull();
  });
});

describe("system prompt", () => {
  test("null shows the default prompt", () => {
    expect(promptText(form(), DEFAULT)).toBe(DEFAULT);
    expect(promptText(form({ systemPrompt: "mine" }), DEFAULT)).toBe("mine");
  });

  test("editing stores the text, and typing the default back returns to null", () => {
    const edited = editPrompt(form(), `${DEFAULT} Be brief.`, DEFAULT);
    expect(edited.systemPrompt).toBe(`${DEFAULT} Be brief.`);
    expect(editPrompt(edited, DEFAULT, DEFAULT).systemPrompt).toBeNull();
  });

  test("restore default saves null", () => {
    const restored = restoreDefaultPrompt(form({ systemPrompt: "mine" }));
    expect(restored.systemPrompt).toBeNull();
    expect(toSettings(restored).system_prompt).toBeNull();
  });

  test("a blank prompt is sent as null", () => {
    expect(toSettings(form({ systemPrompt: "  \n" })).system_prompt).toBeNull();
  });
});

describe("toSettings", () => {
  test("trims the fields and converts the timeout", () => {
    expect(
      toSettings(
        form({
          baseUrl: " http://127.0.0.1:11434/v1 ",
          model: " qwen3 ",
          systemPrompt: "  keep my spacing  ",
          timeoutMs: " 1500 ",
        }),
      ),
    ).toEqual({
      enabled: true,
      base_url: "http://127.0.0.1:11434/v1",
      model: "qwen3",
      system_prompt: "  keep my spacing  ",
      timeout_ms: 1500,
    });
  });
});

describe("backend errors", () => {
  test("known messages become translation keys", () => {
    expect(describeBackendError("model is required").key).toBe(
      "settings.preprocess.errors.modelRequired",
    );
    expect(
      describeBackendError("timeout_ms must be between 500 and 60000").key,
    ).toBe("settings.preprocess.errors.invalidTimeout");
    expect(
      describeBackendError("invalid base_url: relative URL without a base").key,
    ).toBe("settings.preprocess.errors.invalidUrl");
    expect(
      describeBackendError(
        "refusing to send api_key over plain http to a non-local host; use https",
      ).key,
    ).toBe("settings.preprocess.errors.insecureKey");
  });

  test("keychain failures keep the backend detail", () => {
    const raw = "Cannot save the API key in the system keychain (locked).";
    expect(describeBackendError(raw)).toEqual({
      key: "settings.preprocess.errors.keychain",
      params: { detail: raw },
    });
  });

  test("anything else is shown as it came, never dropped", () => {
    expect(describeBackendError("boom")).toEqual({
      key: "settings.preprocess.errors.unknown",
      params: { detail: "boom" },
    });
    expect(describeBackendError(new Error("ipc down")).params).toEqual({
      detail: "ipc down",
    });
  });
});
