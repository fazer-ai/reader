import type { AudioFormat, Lang } from "@/bindings";
import { isKokoroVoiceOf } from "../../../lib/readingLanguages";
import type { RemoteEngineFormState } from "./remoteEngineForm";

/**
 * A speech server people commonly use, with everything but the key filled
 * in. A cloud service enters only if, in its own documentation, it has an
 * OpenAI-compatible /v1/audio/speech, takes at least the app's passages
 * (260 to 360 characters) in one request, answers in PCM or WAV, and has a
 * published price. Checked on 2026-11-29:
 * - AssemblyAI: OpenAI-compatible route, 5,000 characters, PCM at 24 kHz,
 *   US$ 15 per million characters, Brazilian voice aai-nelson. In.
 * - OpenAI: tts-1, tts-1-hd and gpt-4o-mini-tts shut down on 2027-01-06
 *   (retiredModels.ts), and the replacement has no /v1/audio/speech. Out.
 * - DeepInfra (Kokoro, US$ 0.99 per million): no documented input limit.
 * - Together AI: not documented as OpenAI-compatible, no "pcm" format, no
 *   documented input limit.
 * - Fireworks: no REST speech endpoint, only a voice-agent websocket.
 * - OpenRouter: speech route with no documented input limit.
 * - ElevenLabs: its API is not OpenAI-compatible.
 * - Groq: at most 200 characters per request.
 * Kokoro-FastAPI and Speaches were checked against their README and docs.
 */
export interface EnginePreset {
  id: "assemblyai" | "kokoro-fastapi" | "speaches";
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
  /** Extra request fields the service needs, as typed in the form. */
  extraJson?: string;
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

/**
 * The preset with, as its voice, the first of its voices in `lang` (the
 * main reading language), when it lists one: a Kokoro server offers voices
 * in every language the app reads.
 */
export function presetForLanguage(
  preset: EnginePreset,
  lang: Lang,
): EnginePreset {
  const voice = preset.voices.find((v) => isKokoroVoiceOf(v, lang));
  return voice ? { ...preset, voice } : preset;
}

export const ENGINE_PRESETS: EnginePreset[] = [
  {
    id: "assemblyai",
    name: "AssemblyAI",
    baseUrl: "https://tts.us.assemblyai.com/v1/openai",
    model: "assemblyai-tts-1",
    // A voice's own language is the one it speaks: aai-nelson is
    // Brazilian, aai-benicio Portuguese, aai-kyla English.
    voice: "aai-nelson",
    voices: ["aai-nelson", "aai-benicio", "aai-kyla"],
    responseFormat: "pcm",
    pcmSampleRate: 24000,
    needsKey: true,
    // AssemblyAI refuses any speed other than 1, so the request leaves it
    // out and reads at normal speed.
    extraJson: '{"speed": null}',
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
 * The form with the preset's server, model, voice and audio format. The
 * instructions and extra fields give way to the preset's own (usually
 * none): they were written for the server the form pointed at before, and
 * the preset's may reject them.
 * The picker only applies a preset that is not already the checked one.
 */
export const applyEnginePreset = (
  form: RemoteEngineFormState,
  preset: EnginePreset,
): RemoteEngineFormState => ({
  ...form,
  baseUrl: preset.baseUrl,
  model: preset.model,
  voice: preset.voice,
  responseFormat: preset.responseFormat,
  pcmSampleRate: String(preset.pcmSampleRate),
  instructions: "",
  extraJson: preset.extraJson ?? "",
});

/** The preset whose server the form points at, or `null` for a custom one. */
export const matchEnginePreset = (
  form: RemoteEngineFormState,
): EnginePreset | null =>
  ENGINE_PRESETS.find((preset) => sameServer(form.baseUrl, preset.baseUrl)) ??
  null;
