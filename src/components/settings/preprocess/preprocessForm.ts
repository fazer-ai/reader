import type { LlmPreprocessSettings } from "@/bindings";

// Mirrors MIN_TIMEOUT_MS / MAX_TIMEOUT_MS in src-tauri/src/preprocess/llm.rs
// and the default in LlmPreprocessSettings::default().
export const MIN_TIMEOUT_MS = 500;
export const MAX_TIMEOUT_MS = 60000;
export const DEFAULT_TIMEOUT_MS = 8000;

const P = "settings.preprocess";

export interface PreprocessFormState {
  enabled: boolean;
  baseUrl: string;
  model: string;
  /** `null` uses the built-in default prompt. */
  systemPrompt: string | null;
  timeoutMs: string;
  /** Extra request fields as JSON text, empty for none. */
  extraParams: string;
}

/**
 * What the person chose for the API key: `keep` the stored one (or none),
 * `replace` it with the typed value, or `remove` it (go without a key).
 */
export type ApiKeyMode = "keep" | "replace" | "remove";

/** A translation key plus its interpolation values. */
export interface Message {
  key: string;
  params?: Record<string, string>;
}

export const formFromSettings = (
  settings: LlmPreprocessSettings,
): PreprocessFormState => ({
  enabled: settings.enabled ?? false,
  baseUrl: settings.base_url ?? "",
  model: settings.model ?? "",
  systemPrompt: settings.system_prompt ?? null,
  timeoutMs: String(settings.timeout_ms ?? DEFAULT_TIMEOUT_MS),
  extraParams: settings.extra_params ?? "",
});

/** The URL when it parses as http or https, else `null`. */
const parseHttpUrl = (value: string): URL | null => {
  try {
    const url = new URL(value.trim());
    return url.protocol === "http:" || url.protocol === "https:" ? url : null;
  } catch {
    return null;
  }
};

/**
 * `scheme://host[:port]` with the default port omitted, the origin the
 * backend binds the key to. `null` when the URL has no usable origin.
 */
export const originOf = (baseUrl: string): string | null =>
  parseHttpUrl(baseUrl)?.origin ?? null;

/**
 * Origin of the stored key, from what the getter returned: the key is
 * bound to the origin of the saved base URL.
 */
export const storedKeyOriginOf = (
  savedBaseUrl: string,
  hasApiKey: boolean,
): string | null => (hasApiKey ? originOf(savedBaseUrl) : null);

/**
 * The stored key does not follow the endpoint: saving another origin
 * without a new key leaves no key.
 */
export const keyOriginChanged = (
  form: PreprocessFormState,
  storedKeyOrigin: string | null,
): boolean =>
  storedKeyOrigin !== null && originOf(form.baseUrl) !== storedKeyOrigin;

export type KeyAction =
  | { kind: "keep" }
  | { kind: "set"; key: string }
  | { kind: "remove" }
  /**
   * Nothing usable was chosen: "Change" with no new key typed, or the
   * endpoint moved to another origin while keeping the stored key.
   */
  | { kind: "missing" }
  /**
   * A key was typed for another origin (or before any valid URL) and the
   * URL has moved since: it is not sent until retyped or confirmed here.
   */
  | { kind: "unconfirmed" };

/**
 * The key field as the person left it. A typed key remembers the origin
 * of the URL at the time it was typed (`null` when the URL was not
 * valid), so it never follows the URL to another server unnoticed.
 */
export interface KeyDraft {
  mode: ApiKeyMode;
  value: string;
  origin: string | null;
  /** While removing: the draft to restore on "Undo". */
  undo?: KeyDraft;
}

/**
 * Applies typing in the key field. A key typed into an empty field is
 * bound to the current origin. Editing a key already there keeps its
 * origin, so a stray keystroke never authorizes it for another server:
 * that takes clearing the field and typing a new key, or confirming.
 */
export const typeKey = (
  draft: KeyDraft,
  value: string,
  currentOrigin: string | null,
): KeyDraft => {
  const wasEmpty = draft.mode !== "replace" || draft.value.trim() === "";
  return {
    mode: "replace",
    value,
    origin: wasEmpty ? currentOrigin : draft.origin,
  };
};

/**
 * Chooses to go without a key. The previous draft (a typed key and the
 * origin it is bound to) is kept aside until the removal is saved, so
 * "Undo" can bring it back.
 */
export const removeKey = (draft: KeyDraft): KeyDraft => {
  const { undo: _ignored, ...previous } = draft;
  return { mode: "remove", value: "", origin: null, undo: previous };
};

/** Undoes `removeKey`. With nothing kept aside, keeps the saved key. */
export const undoRemove = (draft: KeyDraft): KeyDraft =>
  draft.undo ?? { mode: "keep", value: "", origin: null };

/** The person confirmed the typed key for the current origin. */
export const confirmKeyOrigin = (
  draft: KeyDraft,
  currentOrigin: string | null,
): KeyDraft => ({ ...draft, origin: currentOrigin });

/** A typed key exists and the URL now points to another origin. */
export const typedKeyOriginChanged = (
  form: PreprocessFormState,
  draft: KeyDraft,
): boolean =>
  draft.mode === "replace" &&
  draft.value.trim() !== "" &&
  originOf(form.baseUrl) !== draft.origin;

/**
 * The single place that decides what happens to the key, used both to
 * validate and to build what is sent.
 */
export const keyAction = (
  form: PreprocessFormState,
  storedKeyOrigin: string | null,
  draft: KeyDraft,
): KeyAction => {
  const { mode, value: newKey } = draft;
  const hasStoredKey = storedKeyOrigin !== null;
  if (hasStoredKey && mode === "remove") return { kind: "remove" };
  if (mode === "replace") {
    const typed = newKey.trim();
    if (typed !== "") {
      // While the URL is not valid this is reported as keyNeedsUrl.
      if (
        originOf(form.baseUrl) !== null &&
        typedKeyOriginChanged(form, draft)
      ) {
        return { kind: "unconfirmed" };
      }
      return { kind: "set", key: typed };
    }
    return hasStoredKey ? { kind: "missing" } : { kind: "keep" };
  }
  if (keyOriginChanged(form, storedKeyOrigin)) return { kind: "missing" };
  return { kind: "keep" };
};

/** Key sent to the backend: `null` keeps the stored key, `""` removes it. */
export const apiKeyPayload = (action: KeyAction): string | null => {
  switch (action.kind) {
    case "set":
      return action.key;
    case "remove":
      return "";
    default:
      return null;
  }
};

/** Text shown in the prompt box: the saved prompt or the default one. */
export const promptText = (
  form: PreprocessFormState,
  defaultPrompt: string,
): string => form.systemPrompt ?? defaultPrompt;

/**
 * Applies an edit to the prompt box. Typing back exactly the default prompt
 * goes back to `null`, so future improvements to it still apply.
 */
export const editPrompt = (
  form: PreprocessFormState,
  text: string,
  defaultPrompt: string,
): PreprocessFormState => ({
  ...form,
  systemPrompt: text === defaultPrompt ? null : text,
});

export const restoreDefaultPrompt = (
  form: PreprocessFormState,
): PreprocessFormState => ({ ...form, systemPrompt: null });

export const validateTimeout = (value: string): Message | null => {
  const trimmed = value.trim();
  const timeout = Number(trimmed);
  if (
    trimmed === "" ||
    !Number.isInteger(timeout) ||
    timeout < MIN_TIMEOUT_MS ||
    timeout > MAX_TIMEOUT_MS
  ) {
    return {
      key: `${P}.errors.invalidTimeout`,
      params: { min: String(MIN_TIMEOUT_MS), max: String(MAX_TIMEOUT_MS) },
    };
  }
  return null;
};

/** Values `reasoning_effort` takes (mirrors REASONING_EFFORTS in llm.rs). */
const REASONING_EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh"];

const numberIn = (value: unknown, min: number, max: number): boolean =>
  typeof value === "number" && value >= min && value <= max;

/**
 * The sampling options a person may set, each with its value check
 * (mirrors `check_extra_param` in llm.rs). Retention, logprobs, tools, the
 * token budget and the request's own fields stay under the app's control.
 */
const EXTRA_PARAMS: Record<string, (value: unknown) => boolean> = {
  reasoning_effort: (v) =>
    typeof v === "string" && REASONING_EFFORTS.includes(v),
  top_p: (v) => numberIn(v, 0, 1),
  min_p: (v) => numberIn(v, 0, 1),
  presence_penalty: (v) => numberIn(v, -2, 2),
  frequency_penalty: (v) => numberIn(v, -2, 2),
  repetition_penalty: (v) => numberIn(v, 0, 10) && v !== 0,
  top_k: (v) => Number.isInteger(v) && (v as number) >= 1,
  seed: (v) => Number.isInteger(v),
};

/** The options allowed in the extra parameters, for the hint. */
export const ALLOWED_EXTRA_PARAMS = Object.keys(EXTRA_PARAMS);

/** Empty, or a JSON object of allowed options with valid values. */
export const validateExtraParams = (value: string): Message | null => {
  if (value.trim() === "") return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(value);
  } catch {
    return { key: `${P}.errors.invalidExtraParams` };
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    return { key: `${P}.errors.invalidExtraParams` };
  }
  for (const [field, fieldValue] of Object.entries(parsed)) {
    const check = EXTRA_PARAMS[field];
    if (!check) {
      return {
        key: `${P}.errors.extraParamNotAllowed`,
        params: { key: field },
      };
    }
    if (!check(fieldValue)) {
      return {
        key: `${P}.errors.extraParamInvalidValue`,
        params: { key: field },
      };
    }
  }
  return null;
};

const isLoopbackHost = (hostname: string): boolean => {
  const host = hostname.replace(/^\[|\]$/g, "").toLowerCase();
  return (
    host === "localhost" ||
    host === "::1" ||
    /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host)
  );
};

/**
 * Conservative check on the raw text, for values the URL parser reads
 * differently or rejects: after an optional `scheme:` and any leading
 * slashes or backslashes, an `@` before the first slash, backslash, `?`
 * or `#` counts as userinfo (`a:b@h/v1`, `https:\\a:b@h`).
 */
const rawUserinfo = (url: string): boolean => {
  const colon = url.indexOf(":");
  const rest =
    colon > 0 && /^[A-Za-z0-9+.-]+$/.test(url.slice(0, colon))
      ? url.slice(colon + 1)
      : url;
  const authority = rest.replace(/^[/\\]+/, "").split(/[/\\?#]/)[0] ?? "";
  return authority.includes("@");
};

/**
 * Whether the URL carries a user name or password. Mirrors
 * `url_has_userinfo` in src-tauri/src/settings.rs: the credentials the
 * URL parser finds (it reads `https:///a:b@host` as userinfo), or the raw
 * check above.
 */
export const hasCredentials = (baseUrl: string): boolean => {
  const url = baseUrl.trim();
  let parsed = false;
  try {
    const u = new URL(url);
    parsed = u.username !== "" || u.password !== "";
  } catch {
    // Not a URL: only the raw check applies.
  }
  return parsed || rawUserinfo(url);
};

/**
 * The first problem with the form, or `null` when it can be sent. The
 * backend validates again (the endpoint only when enabled); this gives a
 * clear, translated message before the round trip.
 */
export const validateForm = (
  form: PreprocessFormState,
  storedKeyOrigin: string | null,
  draft: KeyDraft,
): Message | null => {
  const action = keyAction(form, storedKeyOrigin, draft);
  const url = parseHttpUrl(form.baseUrl);
  if (hasCredentials(form.baseUrl)) {
    return { key: `${P}.errors.urlCredentials` };
  }
  if (action.kind === "unconfirmed") {
    return draft.origin === null
      ? { key: `${P}.errors.typedKeyBeforeUrl` }
      : {
          key: `${P}.errors.typedKeyOriginChanged`,
          params: { origin: draft.origin },
        };
  }
  if (action.kind === "missing") {
    return keyOriginChanged(form, storedKeyOrigin)
      ? {
          key: `${P}.errors.keyOriginChanged`,
          params: { origin: storedKeyOrigin ?? "" },
        }
      : { key: `${P}.errors.newKeyRequired` };
  }
  // The key is bound to the endpoint's origin, so it needs one even while
  // the feature is off.
  if (action.kind === "set" && !url) {
    return { key: `${P}.errors.keyNeedsUrl` };
  }
  if (form.enabled) {
    if (!form.baseUrl.trim()) return { key: `${P}.errors.baseUrlRequired` };
    if (!url) return { key: `${P}.errors.invalidUrl` };
    if (!form.model.trim()) return { key: `${P}.errors.modelRequired` };
    const sendsKey =
      action.kind === "set" ||
      (action.kind === "keep" && storedKeyOrigin !== null);
    if (sendsKey && url.protocol === "http:" && !isLoopbackHost(url.hostname)) {
      return { key: `${P}.errors.insecureKey` };
    }
  }
  return (
    validateTimeout(form.timeoutMs) ?? validateExtraParams(form.extraParams)
  );
};

export const toSettings = (
  form: PreprocessFormState,
): LlmPreprocessSettings => ({
  enabled: form.enabled,
  base_url: form.baseUrl.trim(),
  model: form.model.trim(),
  // A blank prompt means the default one, as the backend reads it.
  system_prompt:
    form.systemPrompt === null || form.systemPrompt.trim() === ""
      ? null
      : form.systemPrompt,
  timeout_ms: Number(form.timeoutMs.trim()),
  extra_params: form.extraParams.trim(),
});

/**
 * The backend's keychain messages (src-tauri/src/commands/preprocess.rs).
 * The explanation is in the translation, so only the underlying detail is
 * kept.
 */
const KEYCHAIN_ERRORS: [RegExp, string][] = [
  [
    /^Cannot save the API key in the system keychain \((.*)\)\. Nothing was saved/s,
    "keychainSave",
  ],
  [
    /^Cannot remove the API key from the system keychain: (.*)$/s,
    "keychainRemove",
  ],
  [/^Cannot read the API key from the system keychain: (.*)$/s, "keychainRead"],
];

/**
 * The backend answers with plain English strings. The known ones become
 * translated messages; anything else is shown as it came.
 */
export const describeBackendError = (error: unknown): Message => {
  const raw = error instanceof Error ? error.message : String(error);
  if (raw === "model is required") return { key: `${P}.errors.modelRequired` };
  if (raw.startsWith("timeout_ms must be between")) {
    return {
      key: `${P}.errors.invalidTimeout`,
      params: { min: String(MIN_TIMEOUT_MS), max: String(MAX_TIMEOUT_MS) },
    };
  }
  if (raw.startsWith("Set a valid base URL before the API key")) {
    return { key: `${P}.errors.keyNeedsUrl` };
  }
  if (raw.startsWith("base_url must not contain a user name or password")) {
    return { key: `${P}.errors.urlCredentials` };
  }
  if (
    raw.startsWith("invalid base_url") ||
    raw.startsWith("unsupported base_url scheme")
  ) {
    return { key: `${P}.errors.invalidUrl` };
  }
  if (raw === "extra_params must be a JSON object") {
    return { key: `${P}.errors.invalidExtraParams` };
  }
  const notAllowed = /^extra_params: (.*) is not allowed$/s.exec(raw);
  if (notAllowed) {
    return {
      key: `${P}.errors.extraParamNotAllowed`,
      params: { key: notAllowed[1] },
    };
  }
  const invalidValue = /^extra_params: invalid value for (.*)$/s.exec(raw);
  if (invalidValue) {
    return {
      key: `${P}.errors.extraParamInvalidValue`,
      params: { key: invalidValue[1] },
    };
  }
  if (raw.startsWith("refusing to send api_key over plain http")) {
    return { key: `${P}.errors.insecureKey` };
  }
  if (raw.startsWith("The system keychain did not answer in time.")) {
    return { key: `${P}.errors.keychainTimeout` };
  }
  if (
    raw.startsWith("Another save is still waiting for the system keychain.")
  ) {
    return { key: `${P}.errors.saveExpired` };
  }
  for (const [pattern, name] of KEYCHAIN_ERRORS) {
    const match = pattern.exec(raw);
    if (match) {
      return { key: `${P}.errors.${name}`, params: { detail: match[1] } };
    }
  }
  return { key: `${P}.errors.unknown`, params: { detail: raw } };
};
