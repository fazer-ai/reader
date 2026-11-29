/**
 * Speech models a provider has announced it will shut down, mirrored from
 * src-tauri/src/model_families/retired_models.rs.
 *
 * OpenAI shuts down tts-1, tts-1-hd and gpt-4o-mini-tts (with its dated
 * snapshots) on 2027-01-06. Its replacement, gpt-realtime-2.1-mini, only
 * works through the Realtime API, not /v1/audio/speech (OpenAI's
 * deprecations page, checked on 2026-11-29).
 */
export interface RetiredModel {
  model: string;
  /** Shutdown day, YYYY-MM-DD (UTC). */
  shutdown: string;
}

const OPENAI_HOST = "api.openai.com";
export const OPENAI_SHUTDOWN = "2027-01-06";
export const OPENAI_RETIRED = [
  "tts-1",
  "tts-1-hd",
  "gpt-4o-mini-tts",
  "gpt-4o-mini-tts-2025-03-20",
  "gpt-4o-mini-tts-2025-12-15",
];

/** The retired model this server uses, or `null`. */
export const retiredModel = (
  baseUrl: string,
  model: string,
): RetiredModel | null => {
  let url: URL;
  try {
    url = new URL(baseUrl.trim());
  } catch {
    return null;
  }
  // OpenAI's API answers on HTTPS at the default port (which URL reports
  // as ""), under /v1: any other address on that host is another service,
  // or a typo whose error must stay as it is.
  if (
    url.protocol !== "https:" ||
    url.port !== "" ||
    url.hostname.toLowerCase() !== OPENAI_HOST ||
    (url.pathname !== "/v1" && url.pathname !== "/v1/")
  ) {
    return null;
  }
  const typed = model.trim().toLowerCase();
  const found = OPENAI_RETIRED.find((name) => name === typed);
  return found ? { model: found, shutdown: OPENAI_SHUTDOWN } : null;
};

/** The shutdown day written out in `language` ("January 6, 2027"). */
export const formatShutdown = (shutdown: string, language: string): string => {
  const date = new Date(`${shutdown}T00:00:00Z`);
  try {
    return new Intl.DateTimeFormat(language, {
      dateStyle: "long",
      timeZone: "UTC",
    }).format(date);
  } catch {
    return shutdown;
  }
};

/** Whether the model still works today or has been shut down. */
export const retirementNotice = (
  retired: RetiredModel,
  now: Date = new Date(),
): "upcoming" | "past" =>
  now.toISOString().slice(0, 10) >= retired.shutdown ? "past" : "upcoming";

/**
 * Message parameters with a shutdown `date` (YYYY-MM-DD) written out in
 * `language`. Other parameters pass through.
 */
export const withShutdownDate = (
  params: Record<string, string> | undefined,
  language: string,
): Record<string, string> | undefined =>
  params && /^\d{4}-\d{2}-\d{2}$/.test(params.date ?? "")
    ? { ...params, date: formatShutdown(params.date, language) }
    : params;
