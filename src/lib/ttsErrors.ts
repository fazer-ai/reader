import {
  OPENAI_RETIRED,
  OPENAI_SHUTDOWN,
} from "../components/settings/models/retiredModels";

/**
 * Read errors the app explains in its own words. The backend sends them as
 * a marker (RETIRED_MODEL_ERROR in src-tauri/src/model_families/
 * openai_compatible.rs), which the read path prefixes with
 * "TTS synthesis failed: ". Any other error is shown as it comes.
 */
const RETIRED =
  /^(?:TTS synthesis failed: )?model-retired:([^:]+):(\d{4}-\d{2}-\d{2})$/;

export interface ReadErrorMessage {
  key: string;
  params: Record<string, string>;
}

export const readError = (message: string): ReadErrorMessage | null => {
  const retired = RETIRED.exec(message);
  // Only a model the app knows is retired, on the day it is retired.
  if (
    !retired ||
    !OPENAI_RETIRED.includes(retired[1]) ||
    retired[2] !== OPENAI_SHUTDOWN
  ) {
    return null;
  }
  return {
    key: "errors.modelRetired",
    params: { model: retired[1], date: retired[2] },
  };
};
