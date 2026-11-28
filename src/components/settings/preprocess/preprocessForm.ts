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
  | { kind: "missing" };

/**
 * The single place that decides what happens to the key, used both to
 * validate and to build what is sent.
 */
export const keyAction = (
  form: PreprocessFormState,
  storedKeyOrigin: string | null,
  mode: ApiKeyMode,
  newKey: string,
): KeyAction => {
  const hasStoredKey = storedKeyOrigin !== null;
  if (hasStoredKey && mode === "remove") return { kind: "remove" };
  if (mode === "replace") {
    const typed = newKey.trim();
    if (typed !== "") return { kind: "set", key: typed };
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

const isLoopbackHost = (hostname: string): boolean => {
  const host = hostname.replace(/^\[|\]$/g, "").toLowerCase();
  return (
    host === "localhost" ||
    host === "::1" ||
    /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host)
  );
};

/**
 * Whether the text carries a `user[:password]@` part. Mirrors
 * `url_has_userinfo` in src-tauri/src/settings.rs: it works on the text,
 * so it also catches strings that do not parse as a URL, such as
 * `user:pw@host/v1`. The authority runs from after `scheme://` (or the
 * start) to the first `/`, `?` or `#`.
 */
export const hasCredentials = (baseUrl: string): boolean => {
  const url = baseUrl.trim();
  const sep = url.indexOf("://");
  const start = sep >= 0 && !/[/?#@]/.test(url.slice(0, sep)) ? sep + 3 : 0;
  const rest = url.slice(start);
  const end = rest.search(/[/?#]/);
  const authority = end >= 0 ? rest.slice(0, end) : rest;
  return authority.includes("@");
};

/**
 * The first problem with the form, or `null` when it can be sent. The
 * backend validates again (the endpoint only when enabled); this gives a
 * clear, translated message before the round trip.
 */
export const validateForm = (
  form: PreprocessFormState,
  storedKeyOrigin: string | null,
  mode: ApiKeyMode,
  newKey: string,
): Message | null => {
  const action = keyAction(form, storedKeyOrigin, mode, newKey);
  const url = parseHttpUrl(form.baseUrl);
  if (hasCredentials(form.baseUrl)) {
    return { key: `${P}.errors.urlCredentials` };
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
  return validateTimeout(form.timeoutMs);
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
});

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
  if (raw.startsWith("refusing to send api_key over plain http")) {
    return { key: `${P}.errors.insecureKey` };
  }
  if (raw.includes("system keychain")) {
    return { key: `${P}.errors.keychain`, params: { detail: raw } };
  }
  return { key: `${P}.errors.unknown`, params: { detail: raw } };
};
