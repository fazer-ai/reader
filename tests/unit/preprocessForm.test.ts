import { describe, expect, test } from "bun:test";
import {
  apiKeyPayload,
  describeBackendError,
  editPrompt,
  formFromSettings,
  hasCredentials,
  keyAction,
  keyOriginChanged,
  MAX_TIMEOUT_MS,
  MIN_TIMEOUT_MS,
  originOf,
  type PreprocessFormState,
  promptText,
  restoreDefaultPrompt,
  storedKeyOriginOf,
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

const LOCAL = "http://127.0.0.1:11434";
const REMOTE = "https://llm.example.com";

describe("key origin", () => {
  test("matches the backend's origin: lowercase host, default port omitted", () => {
    expect(originOf(" HTTPS://LLM.Example.com:443/v1 ")).toBe(REMOTE);
    expect(originOf("http://127.0.0.1:11434/v1")).toBe(LOCAL);
    expect(originOf("http://[::1]:11434/v1")).toBe("http://[::1]:11434");
    expect(originOf("")).toBeNull();
    expect(originOf("not a url")).toBeNull();
    expect(originOf("ftp://x/v1")).toBeNull();
  });

  test("the stored key is bound to the saved base URL", () => {
    expect(storedKeyOriginOf("https://llm.example.com/v1", true)).toBe(REMOTE);
    expect(storedKeyOriginOf("https://llm.example.com/v1", false)).toBeNull();
  });

  test("another origin, or no usable one, counts as changed", () => {
    expect(keyOriginChanged(form(), LOCAL)).toBe(false);
    expect(keyOriginChanged(form({ baseUrl: `${LOCAL}/other` }), LOCAL)).toBe(
      false,
    );
    expect(keyOriginChanged(form({ baseUrl: `${REMOTE}/v1` }), LOCAL)).toBe(
      true,
    );
    expect(keyOriginChanged(form({ baseUrl: "" }), LOCAL)).toBe(true);
    expect(keyOriginChanged(form({ baseUrl: `${REMOTE}/v1` }), null)).toBe(
      false,
    );
  });
});

describe("API key action", () => {
  test("keep sends null, so the stored key stays", () => {
    const action = keyAction(form(), LOCAL, "keep", "");
    expect(action).toEqual({ kind: "keep" });
    expect(apiKeyPayload(action)).toBeNull();
  });

  test("remove sends an empty string", () => {
    const action = keyAction(form(), LOCAL, "remove", "ignored");
    expect(action).toEqual({ kind: "remove" });
    expect(apiKeyPayload(action)).toBe("");
  });

  test("change with a typed value sends it trimmed", () => {
    const action = keyAction(form(), LOCAL, "replace", "  sk-new  ");
    expect(action).toEqual({ kind: "set", key: "sk-new" });
    expect(apiKeyPayload(action)).toBe("sk-new");
  });

  test("change with nothing typed is missing, never a removal", () => {
    expect(keyAction(form(), LOCAL, "replace", "   ")).toEqual({
      kind: "missing",
    });
    expect(validateForm(form(), LOCAL, "replace", "  ")?.key).toBe(
      "settings.preprocess.errors.newKeyRequired",
    );
  });

  test("an empty field with no stored key keeps (no key)", () => {
    const action = keyAction(form(), null, "replace", "");
    expect(action).toEqual({ kind: "keep" });
    expect(apiKeyPayload(action)).toBeNull();
  });

  test("remove without a stored key does nothing", () => {
    expect(keyAction(form(), null, "remove", "")).toEqual({ kind: "keep" });
  });

  test("moving to another origin cannot keep the stored key", () => {
    const moved = form({ baseUrl: `${REMOTE}/v1` });
    expect(keyAction(moved, LOCAL, "keep", "")).toEqual({ kind: "missing" });
    expect(validateForm(moved, LOCAL, "keep", "")).toEqual({
      key: "settings.preprocess.errors.keyOriginChanged",
      params: { origin: LOCAL },
    });
    expect(validateForm(moved, LOCAL, "replace", "")?.key).toBe(
      "settings.preprocess.errors.keyOriginChanged",
    );
    // A new key, or going without one on purpose, is accepted.
    expect(validateForm(moved, LOCAL, "replace", "sk-b")).toBeNull();
    expect(apiKeyPayload(keyAction(moved, LOCAL, "replace", "sk-b"))).toBe(
      "sk-b",
    );
    expect(validateForm(moved, LOCAL, "remove", "")).toBeNull();
    expect(apiKeyPayload(keyAction(moved, LOCAL, "remove", ""))).toBe("");
  });

  test("the same origin keeps the key even when the path changes", () => {
    const sameOrigin = form({ baseUrl: `${LOCAL}/api/v1` });
    expect(keyAction(sameOrigin, LOCAL, "keep", "")).toEqual({ kind: "keep" });
    expect(validateForm(sameOrigin, LOCAL, "keep", "")).toBeNull();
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
        null,
        "replace",
        "",
      )?.key,
    ).toBe("settings.preprocess.errors.invalidTimeout");
  });
});

describe("form validation", () => {
  test("a complete local config passes", () => {
    expect(validateForm(form(), null, "replace", "")).toBeNull();
  });

  test("off skips the endpoint checks", () => {
    expect(
      validateForm(
        form({ enabled: false, baseUrl: "", model: "" }),
        null,
        "replace",
        "",
      ),
    ).toBeNull();
  });

  test("on requires a valid http(s) URL and a model", () => {
    expect(validateForm(form({ baseUrl: " " }), null, "keep", "")?.key).toBe(
      "settings.preprocess.errors.baseUrlRequired",
    );
    expect(
      validateForm(form({ baseUrl: "not a url" }), null, "keep", "")?.key,
    ).toBe("settings.preprocess.errors.invalidUrl");
    expect(
      validateForm(form({ baseUrl: "ftp://x/v1" }), null, "keep", "")?.key,
    ).toBe("settings.preprocess.errors.invalidUrl");
    expect(validateForm(form({ model: "  " }), null, "keep", "")?.key).toBe(
      "settings.preprocess.errors.modelRequired",
    );
  });

  test("a new key needs a valid base URL, even while off", () => {
    for (const baseUrl of ["", "not a url"]) {
      expect(
        validateForm(form({ enabled: false, baseUrl }), null, "replace", "sk")
          ?.key,
      ).toBe("settings.preprocess.errors.keyNeedsUrl");
    }
  });

  test("a user name or password in the URL is refused, even while off", () => {
    for (const baseUrl of [
      "https://user:pass@llm.example.com/v1",
      "https://user@llm.example.com/v1",
      // Does not parse as a URL, still refused (as in the backend).
      "user:pw@llm.example.com/v1",
      " https://u:p@[::1]:11434 ",
    ]) {
      expect(validateForm(form({ baseUrl }), null, "replace", "")?.key).toBe(
        "settings.preprocess.errors.urlCredentials",
      );
      expect(
        validateForm(form({ enabled: false, baseUrl }), null, "replace", "")
          ?.key,
      ).toBe("settings.preprocess.errors.urlCredentials");
    }
  });

  test("an @ outside the authority is not a credential", () => {
    for (const baseUrl of [
      "https://llm.example.com/v1?q=a@b",
      "https://llm.example.com/v1/@team",
      "https://llm.example.com/v1#a@b",
    ]) {
      expect(hasCredentials(baseUrl)).toBe(false);
      expect(validateForm(form({ baseUrl }), null, "replace", "")).toBeNull();
    }
  });

  test("a key over plain http is refused outside loopback", () => {
    const remote = form({ baseUrl: "http://llm.example.com/v1" });
    expect(validateForm(remote, null, "replace", "sk")?.key).toBe(
      "settings.preprocess.errors.insecureKey",
    );
    // A stored key that is kept counts too.
    expect(
      validateForm(remote, "http://llm.example.com", "keep", "")?.key,
    ).toBe("settings.preprocess.errors.insecureKey");
    // Removing it, or having none, is fine.
    expect(
      validateForm(remote, "http://llm.example.com", "remove", ""),
    ).toBeNull();
    expect(validateForm(remote, null, "replace", "")).toBeNull();
    // Loopback and https are fine.
    expect(validateForm(form(), LOCAL, "keep", "")).toBeNull();
    expect(
      validateForm(
        form({ baseUrl: "http://[::1]:11434/v1" }),
        null,
        "replace",
        "sk",
      ),
    ).toBeNull();
    expect(
      validateForm(form({ baseUrl: `${REMOTE}/v1` }), REMOTE, "keep", ""),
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

  test("endpoint and key binding errors are translated", () => {
    expect(
      describeBackendError(
        "Set a valid base URL before the API key: the key is bound to it.",
      ),
    ).toEqual({ key: "settings.preprocess.errors.keyNeedsUrl" });
    expect(
      describeBackendError(
        "base_url must not contain a user name or password; use the API key field",
      ),
    ).toEqual({ key: "settings.preprocess.errors.urlCredentials" });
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
