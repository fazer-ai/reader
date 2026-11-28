import { describe, expect, test } from "bun:test";
import {
  DEFAULT_PCM_SAMPLE_RATE,
  emptyForm,
  type RemoteEngineFormState,
  toInput,
  validateForm,
} from "../../src/components/settings/models/remoteEngineForm";

const filled = (
  changes: Partial<RemoteEngineFormState>,
): RemoteEngineFormState => ({
  ...emptyForm(),
  baseUrl: "http://127.0.0.1:8765/v1",
  model: "kokoro",
  voice: "af_heart",
  ...changes,
});

describe("sample rate", () => {
  test("an invalid rate blocks the form in PCM mode", () => {
    for (const pcmSampleRate of ["", "abc", "7999", "192001", "22050.5"]) {
      const error = validateForm(
        filled({ responseFormat: "pcm", pcmSampleRate }),
        null,
        "keep",
        "",
      );
      expect(error?.key).toBe(
        "settings.models.remoteEngine.errors.invalidSampleRate",
      );
    }
  });

  test("in WAV mode the hidden rate never blocks, and a valid one is sent", () => {
    for (const pcmSampleRate of ["", "abc", "7999"]) {
      const form = filled({ responseFormat: "wav", pcmSampleRate });
      expect(validateForm(form, null, "keep", "")).toBeNull();
      expect(toInput(form, false, "keep", "").pcm_sample_rate).toBe(
        DEFAULT_PCM_SAMPLE_RATE,
      );
    }
  });

  test("a valid rate is kept in either mode", () => {
    for (const responseFormat of ["pcm", "wav"] as const) {
      const form = filled({ responseFormat, pcmSampleRate: "16000" });
      expect(validateForm(form, null, "keep", "")).toBeNull();
      expect(toInput(form, false, "keep", "").pcm_sample_rate).toBe(16000);
    }
  });
});
