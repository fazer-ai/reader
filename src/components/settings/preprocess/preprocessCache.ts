import { create } from "zustand";
import { commands, type PreprocessCacheStatus } from "@/bindings";
import { describeBackendError, type Message } from "./preprocessForm";

const C = "settings.preprocess.cache";

/** Cache size for people: kB below 1 MB, MB with one decimal above. */
export const formatCacheSize = (bytes: number, locale?: string): string => {
  const mb = bytes / (1024 * 1024);
  if (mb >= 1) {
    return new Intl.NumberFormat(locale, {
      style: "unit",
      unit: "megabyte",
      maximumFractionDigits: 1,
    }).format(mb);
  }
  return new Intl.NumberFormat(locale, {
    style: "unit",
    unit: "kilobyte",
    maximumFractionDigits: 0,
  }).format(Math.ceil(bytes / 1024));
};

type CacheMessage =
  | { kind: "idle" }
  | ({ kind: "success" } & Message)
  | ({ kind: "error"; detail?: Message } & Message);

interface PreprocessCacheStore {
  /** `null` until read. */
  cache: PreprocessCacheStatus | null;
  message: CacheMessage;
  /** Cache commands running or waiting their turn: the controls wait too. */
  pending: number;
}

export const usePreprocessCacheStore = create<PreprocessCacheStore>(() => ({
  cache: null,
  message: { kind: "idle" },
  pending: 0,
}));

const set = usePreprocessCacheStore.setState;

/**
 * Cache commands run one at a time, in the order they were asked for: a
 * status read asked during a clear (the screen left and opened again)
 * waits for it, so its answer is never older than the clear's, and the
 * controls stay disabled until both are done.
 */
let queue: Promise<void> = Promise.resolve();

const serialized = (op: () => Promise<void>): Promise<void> => {
  set((s) => ({ pending: s.pending + 1 }));
  const done = queue.then(op).finally(() => {
    set((s) => ({ pending: s.pending - 1 }));
  });
  queue = done.catch(() => {});
  return done;
};

type CacheResult =
  | { status: "ok"; data: PreprocessCacheStatus }
  | { status: "error"; error: string };

const failed = (failedKey: string, error: unknown) =>
  set({
    message: {
      kind: "error",
      key: failedKey,
      detail: describeBackendError(error),
    },
  });

/** Reads whether the cache is on and its current size. Leaves the last
 * action's message in place. */
export const loadPreprocessCache = (): Promise<void> =>
  serialized(async () => {
    try {
      const result = await commands.getPreprocessCacheStatus();
      if (result.status === "ok") {
        set({ cache: result.data });
      } else {
        failed(`${C}.loadFailed`, result.error);
      }
    } catch (error) {
      failed(`${C}.loadFailed`, error);
    }
  });

/** Applies right away, for the next reads. */
export const setPreprocessCacheEnabled = (enabled: boolean): Promise<void> =>
  serialized(async () => {
    try {
      const result: CacheResult =
        await commands.setPreprocessCacheEnabled(enabled);
      if (result.status === "ok") {
        set({ cache: result.data, message: { kind: "idle" } });
      } else {
        failed(`${C}.actionFailed`, result.error);
      }
    } catch (error) {
      failed(`${C}.actionFailed`, error);
    }
  });

/** Matches the backend's error for a clear that left entries behind. */
const CLEAR_INCOMPLETE =
  /^preprocessing cache entries could not be deleted: (\d+)$/;

/**
 * Deletes every stored rewrite. When some entries could not be deleted,
 * says so (with how many are left) and shows the size that remains.
 */
export const clearPreprocessCache = (): Promise<void> =>
  serialized(async () => {
    let error: unknown;
    try {
      const result = await commands.clearPreprocessCache();
      if (result.status === "ok") {
        set({
          cache: result.data,
          message: { kind: "success", key: `${C}.cleared` },
        });
        return;
      }
      error = result.error;
    } catch (e) {
      error = e;
    }
    const incomplete = CLEAR_INCOMPLETE.exec(String(error));
    if (!incomplete) {
      failed(`${C}.actionFailed`, error);
      return;
    }
    const message: CacheMessage = {
      kind: "error",
      key: `${C}.clearIncomplete`,
      params: { count: incomplete[1] },
    };
    try {
      const status = await commands.getPreprocessCacheStatus();
      set({
        ...(status.status === "ok" ? { cache: status.data } : {}),
        message,
      });
    } catch {
      set({ message });
    }
  });
