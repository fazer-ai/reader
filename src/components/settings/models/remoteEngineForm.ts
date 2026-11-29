import type {
  AudioFormat,
  RemoteConfigInput,
  RemoteConfigView,
} from "@/bindings";

export const MAX_TIMEOUT_SECS = 600;
export const DEFAULT_TIMEOUT_SECS = 120;
export const DEFAULT_PCM_SAMPLE_RATE = 24000;
export const MIN_PCM_SAMPLE_RATE = 8000;
export const MAX_PCM_SAMPLE_RATE = 192000;

export interface RemoteEngineFormState {
  baseUrl: string;
  model: string;
  voice: string;
  instructions: string;
  extraJson: string;
  timeoutSecs: string;
  responseFormat: AudioFormat;
  pcmSampleRate: string;
}

/**
 * What the person chose for the API key: `keep` the stored one (or none),
 * `replace` it with `newKey`, or `remove` it.
 */
export type ApiKeyMode = "keep" | "replace" | "remove";

/** A translation key plus its interpolation values. */
export interface Message {
  key: string;
  params?: Record<string, string>;
}

export const emptyForm = (): RemoteEngineFormState => ({
  baseUrl: "",
  model: "",
  voice: "",
  instructions: "",
  extraJson: "",
  timeoutSecs: String(DEFAULT_TIMEOUT_SECS),
  responseFormat: "pcm",
  pcmSampleRate: String(DEFAULT_PCM_SAMPLE_RATE),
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
        responseFormat: view.response_format,
        pcmSampleRate: String(view.pcm_sample_rate),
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

/** `scheme://host:port` as the backend computes it (default port filled in). */
export const originOf = (url: URL): string => {
  const scheme = url.protocol.replace(/:$/, "");
  const port = url.port || (scheme === "https" ? "443" : "80");
  return `${scheme}://${url.hostname.toLowerCase()}:${port}`;
};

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
  const typed = newKey.trim();
  if (mode === "replace") {
    if (typed !== "") return { kind: "set", key: typed };
    return hasStoredKey ? { kind: "missing" } : { kind: "keep" };
  }
  return { kind: "keep" };
};

/** Key sent to the backend: `null` keeps the stored key, `""` removes it. */
const apiKeyPayload = (action: KeyAction): string | null => {
  switch (action.kind) {
    case "set":
      return action.key;
    case "remove":
      return "";
    default:
      return null;
  }
};

/**
 * The first problem with the form, or `null` when it can be sent. The
 * backend validates again; this only gives a clear, translated message.
 */
export const validateForm = (
  form: RemoteEngineFormState,
  storedKeyOrigin: string | null,
  mode: ApiKeyMode,
  newKey: string,
  /**
   * Origin of the server the new key was typed for (`originOf` form), or
   * `null` when it was typed before the address was valid. Left out, the
   * typed key is not checked against the address.
   */
  typedKeyOrigin?: string | null,
): Message | null => {
  const base = "settings.models.remoteEngine.errors";
  if (!form.baseUrl.trim() || !form.model.trim() || !form.voice.trim()) {
    return { key: `${base}.required` };
  }
  let url: URL;
  try {
    url = new URL(form.baseUrl.trim());
  } catch {
    return { key: `${base}.invalidUrl` };
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    return { key: `${base}.invalidUrl` };
  }
  const action = keyAction(storedKeyOrigin !== null, mode, newKey);
  if (action.kind === "missing") {
    return { key: `${base}.newKeyRequired` };
  }
  if (
    action.kind === "set" &&
    typedKeyOrigin !== undefined &&
    originOf(url) !== typedKeyOrigin
  ) {
    return typedKeyOrigin === null
      ? { key: `${base}.typedKeyBeforeUrl` }
      : {
          key: `${base}.typedKeyOriginChanged`,
          params: { origin: typedKeyOrigin },
        };
  }
  if (
    action.kind === "keep" &&
    storedKeyOrigin !== null &&
    originOf(url) !== storedKeyOrigin
  ) {
    return {
      key: `${base}.keyOriginChanged`,
      params: { origin: storedKeyOrigin },
    };
  }
  const sendsKey =
    action.kind === "set" ||
    (action.kind === "keep" && storedKeyOrigin !== null);
  if (sendsKey && url.protocol === "http:" && !isLoopbackHost(url.hostname)) {
    return { key: `${base}.insecureKey` };
  }
  if (form.extraJson.trim()) {
    try {
      const parsed: unknown = JSON.parse(form.extraJson);
      if (
        typeof parsed !== "object" ||
        parsed === null ||
        Array.isArray(parsed)
      ) {
        return { key: `${base}.invalidJson` };
      }
    } catch {
      return { key: `${base}.invalidJson` };
    }
  }
  const timeout = Number(form.timeoutSecs);
  if (!Number.isInteger(timeout) || timeout < 1 || timeout > MAX_TIMEOUT_SECS) {
    return { key: `${base}.invalidTimeout` };
  }
  // The rate only applies to PCM: in WAV mode the field is hidden, and
  // whatever it holds is replaced by a valid one (see `toInput`).
  if (form.responseFormat === "pcm" && !isValidSampleRate(form.pcmSampleRate)) {
    return {
      key: `${base}.invalidSampleRate`,
      params: {
        min: String(MIN_PCM_SAMPLE_RATE),
        max: String(MAX_PCM_SAMPLE_RATE),
      },
    };
  }
  return null;
};

const isValidSampleRate = (value: string): boolean => {
  const rate = Number(value);
  return (
    value.trim() !== "" &&
    Number.isInteger(rate) &&
    rate >= MIN_PCM_SAMPLE_RATE &&
    rate <= MAX_PCM_SAMPLE_RATE
  );
};

/** The rate sent: the one typed, or in WAV mode the default if it is not valid. */
export const sampleRateToSend = (form: RemoteEngineFormState): number =>
  form.responseFormat === "wav" && !isValidSampleRate(form.pcmSampleRate)
    ? DEFAULT_PCM_SAMPLE_RATE
    : Number(form.pcmSampleRate);

export const toInput = (
  form: RemoteEngineFormState,
  hasStoredKey: boolean,
  mode: ApiKeyMode,
  newKey: string,
): RemoteConfigInput => ({
  base_url: form.baseUrl.trim(),
  model: form.model.trim(),
  voice: form.voice.trim(),
  instructions: form.instructions.trim(),
  api_key: apiKeyPayload(keyAction(hasStoredKey, mode, newKey)),
  extra_json: form.extraJson.trim(),
  timeout_secs: Number(form.timeoutSecs),
  response_format: form.responseFormat,
  pcm_sample_rate: sampleRateToSend(form),
});
