import { create } from "zustand";
import { commands, type LlmPreprocessStatus } from "@/bindings";
import {
  apiKeyPayload,
  describeBackendError,
  formFromSettings,
  keyAction,
  type KeyDraft,
  type Message,
  type PreprocessFormState,
  storedKeyOriginOf,
  toSettings,
  validateForm,
} from "./preprocessForm";

const P = "settings.preprocess";

// Messages are kept as translation keys and translated at render time, so
// switching the app language neither loses them nor reloads the form.
// An error may carry the backend's error (`detail`), shown as `{{error}}`.
export type Status =
  | { kind: "idle" }
  | { kind: "saving" }
  | ({ kind: "success" } & Message)
  | ({ kind: "error"; detail?: Message } & Message);

/** What the screen is editing, from the saved config onwards. */
export interface Draft {
  /** Origin the stored key is bound to, `null` when there is no key. */
  storedKeyOrigin: string | null;
  defaultPrompt: string;
  defaultPromptFailed: boolean;
  form: PreprocessFormState;
  key: KeyDraft;
}

interface PreprocessStore {
  /** `null` until the saved config has been read. */
  draft: Draft | null;
  loading: boolean;
  /** The save went through but could not be read back: editing stops. */
  locked: boolean;
  status: Status;
}

/**
 * The screen's state lives here, in memory only (no persistence), so
 * leaving the section (for instance to change the language in About)
 * keeps the draft. A typed API key stays in this process's memory until it
 * is saved or the app quits, and never reaches disk from here.
 */
export const usePreprocessStore = create<PreprocessStore>(() => ({
  draft: null,
  loading: false,
  locked: false,
  status: { kind: "idle" },
}));

const noKeyDraft = (hasKey: boolean): KeyDraft => ({
  mode: hasKey ? "keep" : "replace",
  value: "",
  origin: null,
});

const fromStatus = (
  view: LlmPreprocessStatus,
  defaultPrompt: string,
  defaultPromptFailed: boolean,
): Draft => ({
  storedKeyOrigin: storedKeyOriginOf(
    view.settings.base_url ?? "",
    view.has_api_key,
  ),
  defaultPrompt,
  defaultPromptFailed,
  form: formFromSettings(view.settings),
  key: noKeyDraft(view.has_api_key),
});

/**
 * Reads the saved config once. A draft already in memory wins, so coming
 * back to the section never overwrites edits. A failed read leaves no
 * draft, and the next visit tries again.
 */
export const loadPreprocessDraft = async (): Promise<void> => {
  const state = usePreprocessStore.getState();
  if (state.loading) return;
  // After a save that could not be read back, the draft is not trusted:
  // the next visit reads the saved config again.
  if (state.locked) usePreprocessStore.setState({ draft: null, locked: false });
  else if (state.draft) return;
  usePreprocessStore.setState({ loading: true, status: { kind: "idle" } });
  const [settings, prompt] = await Promise.allSettled([
    commands.getLlmPreprocessSettings(),
    commands.getDefaultLlmPreprocessPrompt(),
  ]);
  if (settings.status === "fulfilled") {
    usePreprocessStore.setState({
      loading: false,
      draft: fromStatus(
        settings.value,
        prompt.status === "fulfilled" ? prompt.value : "",
        prompt.status !== "fulfilled",
      ),
    });
  } else {
    usePreprocessStore.setState({
      loading: false,
      status: {
        kind: "error",
        key: `${P}.loadFailed`,
        detail: describeBackendError(settings.reason),
      },
    });
  }
};

/** Applies an edit. A "Settings saved" message no longer applies to it. */
export const editPreprocessDraft = (edit: (draft: Draft) => Draft): void => {
  const { draft, status } = usePreprocessStore.getState();
  if (!draft) return;
  usePreprocessStore.setState({
    draft: edit(draft),
    status: status.kind === "success" ? { kind: "idle" } : status,
  });
};

export const savePreprocessDraft = async (): Promise<void> => {
  const { draft, status } = usePreprocessStore.getState();
  if (!draft || status.kind === "saving") return;
  const { form, storedKeyOrigin, key } = draft;
  const error = validateForm(form, storedKeyOrigin, key);
  if (error) {
    usePreprocessStore.setState({ status: { kind: "error", ...error } });
    return;
  }
  usePreprocessStore.setState({ status: { kind: "saving" } });
  const failed = (err: unknown) =>
    usePreprocessStore.setState({
      status: {
        kind: "error",
        key: `${P}.saveFailed`,
        detail: describeBackendError(err),
      },
    });
  try {
    const result = await commands.setLlmPreprocessSettings(
      toSettings(form),
      apiKeyPayload(keyAction(form, storedKeyOrigin, key)),
    );
    if (result.status !== "ok") {
      failed(result.error);
      return;
    }
  } catch (err) {
    failed(err);
    return;
  }
  try {
    const view = await commands.getLlmPreprocessSettings();
    usePreprocessStore.setState({
      draft: fromStatus(view, draft.defaultPrompt, draft.defaultPromptFailed),
      status: { kind: "success", key: `${P}.saved` },
    });
  } catch (err) {
    // Saved, but the screen could not confirm it: say so instead of
    // showing a stale form as if it were current.
    usePreprocessStore.setState({
      locked: true,
      status: {
        kind: "error",
        key: `${P}.reloadFailed`,
        detail: describeBackendError(err),
      },
    });
  }
};
