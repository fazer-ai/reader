import type { AudioFormat } from "@/bindings";
import type { RemoteEngineFormState } from "./remoteEngineForm";

/**
 * A speech server people commonly use, with everything but the key filled
 * in. Checked against each server's documentation (November 2026):
 * OpenAI's text-to-speech guide, Kokoro-FastAPI's README and Speaches'
 * text-to-speech page. Left out on purpose: ElevenLabs (its API is not
 * OpenAI-compatible) and Groq (its speech endpoint takes at most 200
 * characters per request, shorter than the app's passages).
 */
export interface EnginePreset {
  id: "openai" | "kokoro-fastapi" | "speaches";
  /** Shown as is: a product name, not translated. */
  name: string;
  baseUrl: string;
  model: string;
  voice: string;
  /** Voices offered in a list; any other can still be typed. */
  voices: string[];
  responseFormat: AudioFormat;
  pcmSampleRate: number;
  /** Runs on a paid service that asks for an API key. */
  needsKey: boolean;
}

/** Kokoro voices for the languages the app supports, Brazilian first. */
const KOKORO_VOICES = [
  "pf_dora",
  "pm_alex",
  "pm_santa",
  "af_heart",
  "af_bella",
  "af_nicole",
  "am_michael",
  "am_adam",
  "bf_emma",
  "bm_george",
  "ef_dora",
  "em_alex",
  "ff_siwis",
  "if_sara",
  "im_nicola",
  "jf_alpha",
  "zf_xiaobei",
];

/**
 * Speaches' Kokoro phonemizer rejects Chinese and Japanese
 * (speaches-ai/speaches#647), so it offers the other voices.
 */
const SPEACHES_VOICES = KOKORO_VOICES.filter(
  (voice) => !/^[zj][fm]_/.test(voice),
);

export const ENGINE_PRESETS: EnginePreset[] = [
  {
    id: "openai",
    name: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    model: "gpt-4o-mini-tts",
    voice: "marin",
    voices: [
      "marin",
      "cedar",
      "alloy",
      "ash",
      "ballad",
      "coral",
      "echo",
      "fable",
      "nova",
      "onyx",
      "sage",
      "shimmer",
      "verse",
    ],
    responseFormat: "pcm",
    pcmSampleRate: 24000,
    needsKey: true,
  },
  {
    id: "kokoro-fastapi",
    name: "Kokoro-FastAPI",
    baseUrl: "http://127.0.0.1:8880/v1",
    model: "kokoro",
    voice: "pf_dora",
    voices: KOKORO_VOICES,
    responseFormat: "pcm",
    pcmSampleRate: 24000,
    needsKey: false,
  },
  {
    id: "speaches",
    name: "Speaches",
    baseUrl: "http://127.0.0.1:8000/v1",
    model: "speaches-ai/Kokoro-82M-v1.0-ONNX",
    voice: "pf_dora",
    voices: SPEACHES_VOICES,
    // Speaches documents WAV and MP3, not raw PCM.
    responseFormat: "wav",
    pcmSampleRate: 24000,
    needsKey: false,
  },
];

const sameServer = (a: string, b: string): boolean =>
  a.trim().replace(/\/+$/, "") === b.replace(/\/+$/, "");

/**
 * The form with the preset's server, model, voice and audio format. Moving
 * to another server also drops the instructions and extra fields, which
 * were written for the previous one and may be rejected by the new one.
 */
export const applyEnginePreset = (
  form: RemoteEngineFormState,
  preset: EnginePreset,
): RemoteEngineFormState => {
  const moving = !sameServer(form.baseUrl, preset.baseUrl);
  return {
    ...form,
    baseUrl: preset.baseUrl,
    model: preset.model,
    voice: preset.voice,
    responseFormat: preset.responseFormat,
    pcmSampleRate: String(preset.pcmSampleRate),
    instructions: moving ? "" : form.instructions,
    extraJson: moving ? "" : form.extraJson,
  };
};

/** The preset whose server the form points at, or `null` for a custom one. */
export const matchEnginePreset = (
  form: RemoteEngineFormState,
): EnginePreset | null =>
  ENGINE_PRESETS.find((preset) => sameServer(form.baseUrl, preset.baseUrl)) ??
  null;
