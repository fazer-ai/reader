import type { PreprocessFormState } from "./preprocessForm";

/**
 * A service people commonly use for the rewriting model, with everything
 * but the key filled in. Checked in November 2026 against OpenAI's model
 * list, OpenRouter's model catalog and the default ports of Ollama and LM
 * Studio. The local models are suggestions: the person types the one they
 * downloaded.
 */
export interface PreprocessPreset {
  id: "openai" | "openrouter" | "ollama" | "lmstudio";
  /** Shown as is: a product name, not translated. */
  name: string;
  baseUrl: string;
  model: string;
  /** Extra request fields as JSON text, empty for none. */
  extraParams: string;
  /** Runs on a paid service that asks for an API key. */
  needsKey: boolean;
}

export const PREPROCESS_PRESETS: PreprocessPreset[] = [
  {
    id: "openai",
    name: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    model: "gpt-6-luna",
    // Reasoning defaults to medium, which delays every passage.
    extraParams: '{"reasoning_effort": "none"}',
    needsKey: true,
  },
  {
    id: "openrouter",
    name: "OpenRouter",
    baseUrl: "https://openrouter.ai/api/v1",
    model: "google/gemini-3.5-flash-lite",
    extraParams: "",
    needsKey: true,
  },
  {
    id: "ollama",
    name: "Ollama",
    baseUrl: "http://127.0.0.1:11434/v1",
    model: "gemma3",
    extraParams: "",
    needsKey: false,
  },
  {
    id: "lmstudio",
    name: "LM Studio",
    baseUrl: "http://127.0.0.1:1234/v1",
    model: "google/gemma-3-4b",
    extraParams: "",
    needsKey: false,
  },
];

/** The form with the preset's server, model and extra fields. */
export const applyPreprocessPreset = (
  form: PreprocessFormState,
  preset: PreprocessPreset,
): PreprocessFormState => ({
  ...form,
  baseUrl: preset.baseUrl,
  model: preset.model,
  extraParams: preset.extraParams,
});

const sameServer = (a: string, b: string): boolean =>
  a.trim().replace(/\/+$/, "") === b.replace(/\/+$/, "");

/** The preset whose server the form points at, or `null` for a custom one. */
export const matchPreprocessPreset = (
  form: PreprocessFormState,
): PreprocessPreset | null =>
  PREPROCESS_PRESETS.find((preset) =>
    sameServer(form.baseUrl, preset.baseUrl),
  ) ?? null;
