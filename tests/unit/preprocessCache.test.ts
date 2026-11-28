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
  clearPreprocessCache,
  formatCacheSize,
  loadPreprocessCache,
  setPreprocessCacheEnabled,
  usePreprocessCacheStore,
} = await import("../../src/components/settings/preprocess/preprocessCache");

const status = (enabled: boolean, size_bytes: number) => ({
  enabled,
  size_bytes,
  entries: size_bytes > 0 ? 3 : 0,
});

beforeEach(() => {
  usePreprocessCacheStore.setState({
    cache: null,
    message: { kind: "idle" },
    pending: 0,
  });
  for (const k of Object.keys(handlers)) delete handlers[k];
});

describe("formatCacheSize", () => {
  test("kB below one megabyte, rounded up so a small cache is not 0", () => {
    expect(formatCacheSize(0, "en")).toBe("0 kB");
    expect(formatCacheSize(10, "en")).toBe("1 kB");
    expect(formatCacheSize(512 * 1024, "en")).toBe("512 kB");
  });

  test("MB with one decimal from one megabyte on", () => {
    expect(formatCacheSize(1024 * 1024, "en")).toBe("1 MB");
    expect(formatCacheSize(12.34 * 1024 * 1024, "en")).toBe("12.3 MB");
    expect(formatCacheSize(12.34 * 1024 * 1024, "pt-BR")).toBe("12,3 MB");
  });
});

describe("preprocess cache store", () => {
  test("loads the status", async () => {
    handlers.get_preprocess_cache_status = () => status(true, 2048);
    await loadPreprocessCache();
    expect(usePreprocessCacheStore.getState().cache).toEqual(
      status(true, 2048),
    );
    expect(usePreprocessCacheStore.getState().message.kind).toBe("idle");
  });

  test("turning it off sends the flag and shows the new state", async () => {
    let sent: unknown;
    handlers.set_preprocess_cache_enabled = (args) => {
      sent = args;
      return status(false, 2048);
    };
    await setPreprocessCacheEnabled(false);
    expect(sent).toEqual({ enabled: false });
    expect(usePreprocessCacheStore.getState().cache?.enabled).toBe(false);
  });

  test("clearing reports success and the empty size", async () => {
    handlers.clear_preprocess_cache = () => status(true, 0);
    await clearPreprocessCache();
    const state = usePreprocessCacheStore.getState();
    expect(state.cache?.size_bytes).toBe(0);
    expect(state.message).toEqual({
      kind: "success",
      key: "settings.preprocess.cache.cleared",
    });
  });

  test("a failure keeps the last status and shows the error", async () => {
    usePreprocessCacheStore.setState({ cache: status(true, 2048) });
    handlers.clear_preprocess_cache = () => {
      throw "the app data directory is unavailable";
    };
    await clearPreprocessCache();
    const state = usePreprocessCacheStore.getState();
    expect(state.cache).toEqual(status(true, 2048));
    expect(state.message.kind).toBe("error");
  });

  test("a clear that leaves entries says how many and shows what is left", async () => {
    handlers.clear_preprocess_cache = () => {
      throw "preprocessing cache entries could not be deleted: 2";
    };
    handlers.get_preprocess_cache_status = () => status(true, 4096);
    await clearPreprocessCache();
    const state = usePreprocessCacheStore.getState();
    expect(state.message).toEqual({
      kind: "error",
      key: "settings.preprocess.cache.clearIncomplete",
      params: { count: "2" },
    });
    expect(state.cache?.size_bytes).toBe(4096);
  });

  test("a status read asked during a clear waits for it and keeps its result", async () => {
    usePreprocessCacheStore.setState({ cache: status(true, 8192) });
    let finishClear!: () => void;
    const order: string[] = [];
    handlers.clear_preprocess_cache = () =>
      new Promise((resolve) => {
        order.push("clear");
        finishClear = () => resolve(status(true, 0));
      });
    handlers.get_preprocess_cache_status = () => {
      order.push("status");
      return status(true, 0);
    };
    const clearing = clearPreprocessCache();
    // The screen is left and opened again while the clear runs.
    const loading = loadPreprocessCache();
    await new Promise((r) => setTimeout(r, 20));
    expect(order).toEqual(["clear"]);
    expect(usePreprocessCacheStore.getState().pending).toBe(2);
    finishClear();
    await Promise.all([clearing, loading]);
    expect(order).toEqual(["clear", "status"]);
    const state = usePreprocessCacheStore.getState();
    expect(state.pending).toBe(0);
    expect(state.cache?.size_bytes).toBe(0);
    expect(state.message).toEqual({
      kind: "success",
      key: "settings.preprocess.cache.cleared",
    });
  });

  test("a failed command still lets the next one run", async () => {
    handlers.set_preprocess_cache_enabled = () => {
      throw "store locked";
    };
    handlers.get_preprocess_cache_status = () => status(false, 10);
    await setPreprocessCacheEnabled(false);
    await loadPreprocessCache();
    const state = usePreprocessCacheStore.getState();
    expect(state.cache).toEqual(status(false, 10));
    expect(state.pending).toBe(0);
  });
});
