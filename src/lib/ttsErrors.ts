/**
 * Read errors the app explains in its own words. The backend sends them as
 * a marker (RETIRED_MODEL_ERROR in src-tauri/src/model_families/
 * openai_compatible.rs); any other error is shown as it comes.
 */
const RETIRED = /^model-retired:([^:]+):(\d{4}-\d{2}-\d{2})$/;

export interface ReadErrorMessage {
  key: string;
  params: Record<string, string>;
}

export const readError = (message: string): ReadErrorMessage | null => {
  const retired = RETIRED.exec(message);
  return retired
    ? {
        key: "errors.modelRetired",
        params: { model: retired[1], date: retired[2] },
      }
    : null;
};
