import { describe, expect, test } from "bun:test";
import {
  apiKeyPayload,
  type ApiKeyMode,
  describeBackendError,
  editPrompt,
  formFromSettings,
  hasCredentials,
  type KeyDraft,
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
  typedKeyOriginChanged,
  typeKey,
  confirmKeyOrigin,
  removeKey,
  undoRemove,
  validateExtraParams,
  validateForm,
  validateTimeout,
} from "../../src/components/settings/preprocess/preprocessForm";

const DEFAULT = "Rewrite the text so it reads well aloud.";
const LOCAL = "http://127.0.0.1:11434";
const REMOTE = "https://llm.example.com";

const form = (
  overrides: Partial<PreprocessFormState> = {},
): PreprocessFormState => ({
  enabled: true,
  baseUrl: "http://127.0.0.1:11434/v1",
  model: "qwen3:4b",
  systemPrompt: null,
  timeoutMs: "8000",
  extraParams: "",
  ...overrides,
});

/** A key draft. A typed key is bound to `origin` (LOCAL by default). */
const key = (
  mode: ApiKeyMode,
  value = "",
  origin: string | null = LOCAL,
): KeyDraft => ({ mode, value, origin });

describe("formFromSettings", () => {
  test("fills missing fields with the backend defaults", () => {
    expect(formFromSettings({})).toEqual({
      enabled: false,
      baseUrl: "",
      model: "",
      systemPrompt: null,
      timeoutMs: "8000",
      extraParams: "",
    });
  });

  test("keeps a saved prompt and a null prompt apart", () => {
    expect(formFromSettings({ system_prompt: "mine" }).systemPrompt).toBe(
      "mine",
    );
    expect(formFromSettings({ system_prompt: null }).systemPrompt).toBeNull();
  });
});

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
    const action = keyAction(form(), LOCAL, key("keep"));
    expect(action).toEqual({ kind: "keep" });
    expect(apiKeyPayload(action)).toBeNull();
  });

  test("remove sends an empty string", () => {
    const action = keyAction(form(), LOCAL, key("remove", "ignored"));
    expect(action).toEqual({ kind: "remove" });
    expect(apiKeyPayload(action)).toBe("");
  });

  test("change with a typed value sends it trimmed", () => {
    const action = keyAction(form(), LOCAL, key("replace", "  sk-new  "));
    expect(action).toEqual({ kind: "set", key: "sk-new" });
    expect(apiKeyPayload(action)).toBe("sk-new");
  });

  test("change with nothing typed is missing, never a removal", () => {
    expect(keyAction(form(), LOCAL, key("replace", "   "))).toEqual({
      kind: "missing",
    });
    expect(validateForm(form(), LOCAL, key("replace", "  "))?.key).toBe(
      "settings.preprocess.errors.newKeyRequired",
    );
  });

  test("an empty field with no stored key keeps (no key)", () => {
    const action = keyAction(form(), null, key("replace"));
    expect(action).toEqual({ kind: "keep" });
    expect(apiKeyPayload(action)).toBeNull();
  });

  test("remove without a stored key does nothing", () => {
    expect(keyAction(form(), null, key("remove"))).toEqual({ kind: "keep" });
  });

  test("moving to another origin cannot keep the stored key", () => {
    const moved = form({ baseUrl: `${REMOTE}/v1` });
    expect(keyAction(moved, LOCAL, key("keep"))).toEqual({ kind: "missing" });
    expect(validateForm(moved, LOCAL, key("keep"))).toEqual({
      key: "settings.preprocess.errors.keyOriginChanged",
      params: { origin: LOCAL },
    });
    expect(validateForm(moved, LOCAL, key("replace", "", REMOTE))?.key).toBe(
      "settings.preprocess.errors.keyOriginChanged",
    );
    // A new key typed for the new origin, or going without one on purpose,
    // is accepted.
    expect(validateForm(moved, LOCAL, key("replace", "sk-b", REMOTE))).toBe(
      null,
    );
    expect(
      apiKeyPayload(keyAction(moved, LOCAL, key("replace", "sk-b", REMOTE))),
    ).toBe("sk-b");
    expect(validateForm(moved, LOCAL, key("remove"))).toBeNull();
    expect(apiKeyPayload(keyAction(moved, LOCAL, key("remove")))).toBe("");
  });

  test("the same origin keeps the key even when the path changes", () => {
    const sameOrigin = form({ baseUrl: `${LOCAL}/api/v1` });
    expect(keyAction(sameOrigin, LOCAL, key("keep"))).toEqual({
      kind: "keep",
    });
    expect(validateForm(sameOrigin, LOCAL, key("keep"))).toBeNull();
  });
});

describe("a typed key is bound to the origin it was typed for", () => {
  const A = "https://a.example";
  const B = "https://b.example";

  test("a key typed for A is not sent after the URL moves to B", () => {
    const draft = key("replace", "sk-a", A);
    const atB = form({ baseUrl: `${B}/v1` });
    expect(typedKeyOriginChanged(atB, draft)).toBe(true);
    expect(keyAction(atB, null, draft)).toEqual({ kind: "unconfirmed" });
    expect(apiKeyPayload(keyAction(atB, null, draft))).toBeNull();
    expect(validateForm(atB, null, draft)).toEqual({
      key: "settings.preprocess.errors.typedKeyOriginChanged",
      params: { origin: A },
    });
  });

  test("also when a key was already stored for A", () => {
    const draft = key("replace", "sk-a2", A);
    const atB = form({ baseUrl: `${B}/v1` });
    expect(validateForm(atB, A, draft)?.key).toBe(
      "settings.preprocess.errors.typedKeyOriginChanged",
    );
  });

  test("a key typed before any valid URL needs confirming, with its own message", () => {
    const draft = key("replace", "sk", null);
    expect(validateForm(form({ baseUrl: `${B}/v1` }), null, draft)).toEqual({
      key: "settings.preprocess.errors.typedKeyBeforeUrl",
    });
  });

  test("editing a moved key keeps its original origin", () => {
    const moved = key("replace", "sk-a", A);
    // An accidental space, or any partial edit, does not rebind it to B.
    const edited = typeKey(moved, "sk-a ", B);
    expect(edited).toEqual({ mode: "replace", value: "sk-a ", origin: A });
    expect(validateForm(form({ baseUrl: `${B}/v1` }), null, edited)?.key).toBe(
      "settings.preprocess.errors.typedKeyOriginChanged",
    );
    expect(typeKey(moved, "sk", B).origin).toBe(A);
  });

  test("only a key typed from an empty field binds to the current origin", () => {
    const cleared = typeKey(key("replace", "sk-a", A), "", B);
    expect(cleared.value).toBe("");
    const fresh = typeKey(cleared, "sk-b", B);
    expect(fresh).toEqual({ mode: "replace", value: "sk-b", origin: B });
    // From "keep" (field not shown before) it is a fresh key too.
    expect(typeKey(key("keep", "", null), "sk-c", B).origin).toBe(B);
    // A blank value counts as empty.
    expect(typeKey(key("replace", "  ", A), "sk-d", B).origin).toBe(B);
  });

  test("undoing a removal restores the typed key with its origin", () => {
    const typed = key("replace", "sk-b", B);
    const removing = removeKey(typed);
    expect(removing.mode).toBe("remove");
    expect(removing.value).toBe("");
    // Nothing typed is sent while removing.
    expect(
      apiKeyPayload(keyAction(form({ baseUrl: `${B}/v1` }), A, removing)),
    ).toBe("");
    expect(undoRemove(removing)).toEqual(typed);
    // A moved key keeps its original origin through remove and undo.
    const moved = key("replace", "sk-a", A);
    expect(undoRemove(removeKey(moved))).toEqual(moved);
  });

  test("undoing a removal of the saved key goes back to keeping it", () => {
    expect(undoRemove(removeKey(key("keep", "", null)))).toEqual(
      key("keep", "", null),
    );
    // Without anything to restore, undo keeps the saved key.
    expect(undoRemove(key("remove", "", null))).toEqual(key("keep", "", null));
  });

  test("confirming binds it to the current origin", () => {
    expect(confirmKeyOrigin(key("replace", "sk-a", A), B)).toEqual({
      mode: "replace",
      value: "sk-a",
      origin: B,
    });
  });

  test("retyping or confirming binds it to the current origin", () => {
    const atB = form({ baseUrl: `${B}/v1` });
    expect(validateForm(atB, null, key("replace", "sk-a", B))).toBeNull();
    expect(keyAction(atB, null, key("replace", "sk-a", B))).toEqual({
      kind: "set",
      key: "sk-a",
    });
  });

  test("a path change on the same origin keeps the typed key", () => {
    const draft = key("replace", "sk-a", A);
    expect(typedKeyOriginChanged(form({ baseUrl: `${A}/other` }), draft)).toBe(
      false,
    );
    expect(
      validateForm(form({ baseUrl: `${A}/other` }), null, draft),
    ).toBeNull();
  });

  test("an empty draft is never bound", () => {
    expect(
      typedKeyOriginChanged(
        form({ baseUrl: `${B}/v1` }),
        key("replace", "", A),
      ),
    ).toBe(false);
  });
});

describe("timeout validation", () => {
  test("accepts the bounds", () => {
    expect(validateTimeout(String(MIN_TIMEOUT_MS))).toBeNull();
    expect(validateTimeout(String(MAX_TIMEOUT_MS))).toBeNull();
    expect(validateTimeout("501")).toBeNull();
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
        key("replace"),
      )?.key,
    ).toBe("settings.preprocess.errors.invalidTimeout");
  });
});

describe("form validation", () => {
  test("a complete local config passes", () => {
    expect(validateForm(form(), null, key("replace"))).toBeNull();
  });

  test("off skips the endpoint checks", () => {
    expect(
      validateForm(
        form({ enabled: false, baseUrl: "", model: "" }),
        null,
        key("replace"),
      ),
    ).toBeNull();
  });

  test("on requires a valid http(s) URL and a model", () => {
    expect(validateForm(form({ baseUrl: " " }), null, key("keep"))?.key).toBe(
      "settings.preprocess.errors.baseUrlRequired",
    );
    expect(
      validateForm(form({ baseUrl: "not a url" }), null, key("keep"))?.key,
    ).toBe("settings.preprocess.errors.invalidUrl");
    expect(
      validateForm(form({ baseUrl: "ftp://x/v1" }), null, key("keep"))?.key,
    ).toBe("settings.preprocess.errors.invalidUrl");
    expect(validateForm(form({ model: "  " }), null, key("keep"))?.key).toBe(
      "settings.preprocess.errors.modelRequired",
    );
  });

  test("a new key needs a valid base URL, even while off", () => {
    for (const baseUrl of ["", "not a url"]) {
      expect(
        validateForm(
          form({ enabled: false, baseUrl }),
          null,
          key("replace", "sk", null),
        )?.key,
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
      // The parser skips the extra slash and reads alice:secret as userinfo.
      "https:///alice:secret@llm.example.com/v1",
      // Backslashes and an empty user name.
      "https:\\\\a:b@llm.example.com/v1",
      "https://:secret@llm.example.com/v1",
      "https://@llm.example.com/v1",
    ]) {
      expect(hasCredentials(baseUrl)).toBe(true);
      expect(validateForm(form({ baseUrl }), null, key("replace"))?.key).toBe(
        "settings.preprocess.errors.urlCredentials",
      );
      expect(
        validateForm(form({ enabled: false, baseUrl }), null, key("replace"))
          ?.key,
      ).toBe("settings.preprocess.errors.urlCredentials");
    }
  });

  test("an @ outside the authority is not a credential", () => {
    for (const baseUrl of [
      "https://llm.example.com/v1?q=a@b",
      "https://llm.example.com/v1/@team",
      "https://llm.example.com/v1#a@b",
      "https://llm.example.com\\v1@x",
    ]) {
      expect(hasCredentials(baseUrl)).toBe(false);
    }
    expect(
      validateForm(
        form({ baseUrl: "https://llm.example.com/v1?q=a@b" }),
        null,
        key("replace"),
      ),
    ).toBeNull();
  });

  test("a key over plain http is refused outside loopback", () => {
    const remote = form({ baseUrl: "http://llm.example.com/v1" });
    const remoteOrigin = "http://llm.example.com";
    expect(
      validateForm(remote, null, key("replace", "sk", remoteOrigin))?.key,
    ).toBe("settings.preprocess.errors.insecureKey");
    // A stored key that is kept counts too.
    expect(validateForm(remote, remoteOrigin, key("keep"))?.key).toBe(
      "settings.preprocess.errors.insecureKey",
    );
    // Removing it, or having none, is fine.
    expect(validateForm(remote, remoteOrigin, key("remove"))).toBeNull();
    expect(validateForm(remote, null, key("replace"))).toBeNull();
    // Loopback and https are fine.
    expect(validateForm(form(), LOCAL, key("keep"))).toBeNull();
    expect(
      validateForm(
        form({ baseUrl: "http://[::1]:11434/v1" }),
        null,
        key("replace", "sk", "http://[::1]:11434"),
      ),
    ).toBeNull();
    expect(
      validateForm(form({ baseUrl: `${REMOTE}/v1` }), REMOTE, key("keep")),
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
          extraParams: ' {"reasoning_effort": "none"} ',
        }),
      ),
    ).toEqual({
      enabled: true,
      base_url: "http://127.0.0.1:11434/v1",
      model: "qwen3",
      system_prompt: "  keep my spacing  ",
      timeout_ms: 1500,
      extra_params: '{"reasoning_effort": "none"}',
    });
  });
});

describe("extra parameters", () => {
  test("empty or a JSON object of allowed sampling options", () => {
    expect(validateExtraParams("")).toBeNull();
    expect(validateExtraParams('{"reasoning_effort": "none"}')).toBeNull();
    expect(
      validateExtraParams('{"top_p": 0.9, "seed": 7, "top_k": 40}'),
    ).toBeNull();
    for (const bad of ["{", "[1]", "null", '"x"', "3"]) {
      expect(validateExtraParams(bad)?.key).toBe(
        "settings.preprocess.errors.invalidExtraParams",
      );
    }
    for (const field of [
      "store",
      "metadata",
      "logprobs",
      "max_completion_tokens",
      "tools",
      "n",
      "stream",
      "model",
    ]) {
      expect(validateExtraParams(`{"${field}": 1}`)).toEqual({
        key: "settings.preprocess.errors.extraParamNotAllowed",
        params: { key: field },
      });
    }
    expect(validateExtraParams('{"reasoning_effort": "bogus"}')).toEqual({
      key: "settings.preprocess.errors.extraParamInvalidValue",
      params: { key: "reasoning_effort" },
    });
  });

  test("the form refuses invalid extra parameters", () => {
    expect(
      validateForm(form({ extraParams: "nope" }), null, key("keep"))?.key,
    ).toBe("settings.preprocess.errors.invalidExtraParams");
    expect(describeBackendError("extra_params must be a JSON object").key).toBe(
      "settings.preprocess.errors.invalidExtraParams",
    );
    expect(describeBackendError("extra_params: store is not allowed")).toEqual({
      key: "settings.preprocess.errors.extraParamNotAllowed",
      params: { key: "store" },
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

  test("keychain failures keep only the technical detail", () => {
    expect(
      describeBackendError(
        "Cannot save the API key in the system keychain (system keychain error: locked). Nothing was saved: the key is never stored in the settings file.",
      ),
    ).toEqual({
      key: "settings.preprocess.errors.keychainSave",
      params: { detail: "system keychain error: locked" },
    });
    expect(
      describeBackendError(
        "Cannot remove the API key from the system keychain: system keychain error: locked",
      ),
    ).toEqual({
      key: "settings.preprocess.errors.keychainRemove",
      params: { detail: "system keychain error: locked" },
    });
    expect(
      describeBackendError(
        "Cannot read the API key from the system keychain: system keychain error: locked",
      ),
    ).toEqual({
      key: "settings.preprocess.errors.keychainRead",
      params: { detail: "system keychain error: locked" },
    });
    expect(
      describeBackendError(
        "The system keychain did not answer in time. The change is saved if it answers later; open these settings again to check.",
      ),
    ).toEqual({ key: "settings.preprocess.errors.keychainTimeout" });
    expect(
      describeBackendError(
        "Another save is still waiting for the system keychain. Nothing was changed: try again.",
      ),
    ).toEqual({ key: "settings.preprocess.errors.saveExpired" });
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
