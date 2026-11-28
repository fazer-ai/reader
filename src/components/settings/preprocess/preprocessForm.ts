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
 * `replace` it with the typed value, or `remove` it.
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

export type KeyAction =
  | { kind: "keep" }
  | { kind: "set"; key: string }
  | { kind: "remove" }
  /** "Change" was chosen but no new key was typed. */
  | { kind: "missing" };

/**
 * The single place that decides what happens to the key, used both to
 * validate and to build what is sent.
 */
export const keyAction = (
  hasStoredKey: boolean,
  mode: ApiKeyMode,
  newKey: string,
): KeyAction => {
  if (hasStoredKey && mode === "remove") return { kind: "remove" };
  if (mode === "replace") {
    const typed = newKey.trim();
    if (typed !== "") return { kind: "set", key: typed };
    return hasStoredKey ? { kind: "missing" } : { kind: "keep" };
  }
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
 * The first problem with the form, or `null` when it can be sent. The
 * backend validates again (and only when enabled); this gives a clear,
 * translated message before the round trip.
 */
export const validateForm = (
  form: PreprocessFormState,
  hasStoredKey: boolean,
  mode: ApiKeyMode,
  newKey: string,
): Message | null => {
  const action = keyAction(hasStoredKey, mode, newKey);
  if (action.kind === "missing") {
    return { key: `${P}.errors.newKeyRequired` };
  }
  if (form.enabled) {
    if (!form.baseUrl.trim()) return { key: `${P}.errors.baseUrlRequired` };
    let url: URL;
    try {
      url = new URL(form.baseUrl.trim());
    } catch {
      return { key: `${P}.errors.invalidUrl` };
    }
    if (url.protocol !== "http:" && url.protocol !== "https:") {
      return { key: `${P}.errors.invalidUrl` };
    }
    if (!form.model.trim()) return { key: `${P}.errors.modelRequired` };
    const sendsKey =
      action.kind === "set" || (action.kind === "keep" && hasStoredKey);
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
