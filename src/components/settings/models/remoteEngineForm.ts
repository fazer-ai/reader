import type { RemoteConfigInput, RemoteConfigView } from "@/bindings";

export const MAX_TIMEOUT_SECS = 600;
export const DEFAULT_TIMEOUT_SECS = 120;

export interface RemoteEngineFormState {
  baseUrl: string;
  model: string;
  voice: string;
  instructions: string;
  extraJson: string;
  timeoutSecs: string;
}

/**
 * What happens to the API key on save: `keep` leaves the stored one (or none),
 * `replace` sends `newKey`, `remove` deletes the stored key.
 */
export type ApiKeyMode = "keep" | "replace" | "remove";

export const emptyForm = (): RemoteEngineFormState => ({
  baseUrl: "",
  model: "",
  voice: "",
  instructions: "",
  extraJson: "",
  timeoutSecs: String(DEFAULT_TIMEOUT_SECS),
});

export const formFromView = (
  view: RemoteConfigView | null,
): RemoteEngineFormState =>
  view
    ? {
        baseUrl: view.base_url,
        model: view.model,
        voice: view.voice,
        instructions: view.instructions,
        extraJson: view.extra_json,
        timeoutSecs: String(view.timeout_secs),
      }
    : emptyForm();

const isLoopbackHost = (hostname: string): boolean => {
  const host = hostname.replace(/^\[|\]$/g, "").toLowerCase();
  return (
    host === "localhost" ||
    host === "::1" ||
    /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host)
  );
};

/** Key sent to the backend: `null` keeps the stored key, `""` removes it. */
export const apiKeyPayload = (
  mode: ApiKeyMode,
  newKey: string,
): string | null => {
  if (mode === "remove") return "";
  if (mode === "replace" && newKey.trim() !== "") return newKey.trim();
  return null;
};

/**
 * Translation key of the first problem with the form, or `null` when it can
 * be sent. The backend validates again; this only gives a clear message.
 */
export const validateForm = (
  form: RemoteEngineFormState,
  hasStoredKey: boolean,
  keyMode: ApiKeyMode,
  newKey: string,
): string | null => {
  const base = "settings.models.remoteEngine.errors";
  if (!form.baseUrl.trim() || !form.model.trim() || !form.voice.trim()) {
    return `${base}.required`;
  }
  let url: URL;
  try {
    url = new URL(form.baseUrl.trim());
  } catch {
    return `${base}.invalidUrl`;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    return `${base}.invalidUrl`;
  }
  const sendsKey =
    (keyMode === "keep" && hasStoredKey) ||
    (keyMode === "replace" && newKey.trim() !== "");
  if (sendsKey && url.protocol === "http:" && !isLoopbackHost(url.hostname)) {
    return `${base}.insecureKey`;
  }
  if (form.extraJson.trim()) {
    try {
      const parsed: unknown = JSON.parse(form.extraJson);
      if (
        typeof parsed !== "object" ||
        parsed === null ||
        Array.isArray(parsed)
      ) {
        return `${base}.invalidJson`;
      }
    } catch {
      return `${base}.invalidJson`;
    }
  }
  const timeout = Number(form.timeoutSecs);
  if (!Number.isInteger(timeout) || timeout < 1 || timeout > MAX_TIMEOUT_SECS) {
    return `${base}.invalidTimeout`;
  }
  return null;
};

export const toInput = (
  form: RemoteEngineFormState,
  keyMode: ApiKeyMode,
  newKey: string,
): RemoteConfigInput => ({
  base_url: form.baseUrl.trim(),
  model: form.model.trim(),
  voice: form.voice.trim(),
  instructions: form.instructions.trim(),
  api_key: apiKeyPayload(keyMode, newKey),
  extra_json: form.extraJson.trim(),
  timeout_secs: Number(form.timeoutSecs),
});
