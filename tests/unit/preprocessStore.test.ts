import { beforeEach, describe, expect, test } from "bun:test";

// A fake Tauri IPC: each command answers through `handlers`.
type Handler = (args: any) => unknown;
const handlers: Record<string, Handler> = {};
(globalThis as any).window = {
  __TAURI_INTERNALS__: {
    invoke: async (cmd: string, args: unknown) => {
      const handler = handlers[cmd];
      if (!handler) throw new Error(`unexpected command ${cmd}`);
      return handler(args);
    },
  },
};

const {
  editPreprocessDraft,
  loadPreprocessDraft,
  savePreprocessDraft,
  usePreprocessStore,
} = await import("../../src/components/settings/preprocess/preprocessStore");
const { removeKey } = await import(
  "../../src/components/settings/preprocess/preprocessForm"
);

const saved = {
  enabled: true,
  base_url: "https://llm.example.com/v1",
  model: "qwen3",
  system_prompt: null,
  timeout_ms: 8000,
  extra_params: "",
};

const deferred = <T>() => {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

const typeNewKey = (value: string) =>
  editPreprocessDraft((d) => ({
    ...d,
    key: { mode: "replace", value, origin: "https://llm.example.com" },
  }));

beforeEach(async () => {
  usePreprocessStore.setState({
    draft: null,
    loading: false,
    status: { kind: "idle" },
  });
  for (const k of Object.keys(handlers)) delete handlers[k];
  handlers.get_llm_preprocess_settings = () => ({
    settings: saved,
    has_api_key: false,
  });
  handlers.get_default_llm_preprocess_prompt = () => "default";
  handlers.set_llm_preprocess_settings = () => null;
  await loadPreprocessDraft();
});

describe("saving", () => {
  test("the typed key leaves memory as soon as the setter succeeds", async () => {
    typeNewKey("sk-secret");
    const readBack = deferred<unknown>();
    handlers.get_llm_preprocess_settings = () => readBack.promise;
    const saving = savePreprocessDraft();
    // Let the setter resolve; the read back is still pending.
    await new Promise((r) => setTimeout(r, 0));
    expect(JSON.stringify(usePreprocessStore.getState())).not.toContain(
      "sk-secret",
    );
    readBack.resolve({ settings: saved, has_api_key: true });
    await saving;
    expect(usePreprocessStore.getState().status).toEqual({
      kind: "success",
      key: "settings.preprocess.saved",
    });
  });

  test("a failed read back drops the unconfirmed draft and can be retried", async () => {
    typeNewKey("sk-secret");
    editPreprocessDraft((d) => ({
      ...d,
      form: { ...d.form, model: "edited" },
    }));
    handlers.get_llm_preprocess_settings = () => {
      throw "ipc down";
    };
    await savePreprocessDraft();
    const state = usePreprocessStore.getState();
    expect(state.draft).toBeNull();
    expect(JSON.stringify(state)).not.toContain("sk-secret");
    expect(state.status).toMatchObject({
      kind: "error",
      key: "settings.preprocess.reloadFailed",
    });

    handlers.get_llm_preprocess_settings = () => ({
      settings: { ...saved, model: "edited" },
      has_api_key: true,
    });
    await loadPreprocessDraft();
    const retried = usePreprocessStore.getState();
    expect(retried.draft?.form.model).toBe("edited");
    expect(retried.draft?.storedKeyOrigin).toBe("https://llm.example.com");
    expect(retried.status).toEqual({ kind: "idle" });
  });

  test("a refused save keeps the draft and the typed key", async () => {
    typeNewKey("sk-secret");
    handlers.set_llm_preprocess_settings = () => {
      throw "boom";
    };
    await savePreprocessDraft();
    const state = usePreprocessStore.getState();
    expect(state.draft?.key.value).toBe("sk-secret");
    expect(state.status).toMatchObject({
      kind: "error",
      key: "settings.preprocess.saveFailed",
    });
  });

  test("a saved removal drops the key kept for undo", async () => {
    handlers.get_llm_preprocess_settings = () => ({
      settings: saved,
      has_api_key: true,
    });
    usePreprocessStore.setState({ draft: null });
    await loadPreprocessDraft();
    editPreprocessDraft((d) => ({
      ...d,
      key: removeKey({
        mode: "replace",
        value: "sk-secret",
        origin: "https://llm.example.com",
      }),
    }));
    const readBack = deferred<unknown>();
    handlers.get_llm_preprocess_settings = () => readBack.promise;
    const saving = savePreprocessDraft();
    await new Promise((r) => setTimeout(r, 0));
    expect(JSON.stringify(usePreprocessStore.getState())).not.toContain(
      "sk-secret",
    );
    readBack.resolve({ settings: saved, has_api_key: false });
    await saving;
  });
});
