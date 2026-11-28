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
  | { kind: "busy" }
  | ({ kind: "success" } & Message)
  | ({ kind: "error"; detail?: Message } & Message);

interface PreprocessCacheStore {
  /** `null` until read. */
  cache: PreprocessCacheStatus | null;
  message: CacheMessage;
}

export const usePreprocessCacheStore = create<PreprocessCacheStore>(() => ({
  cache: null,
  message: { kind: "idle" },
}));

type CacheResult =
  | { status: "ok"; data: PreprocessCacheStatus }
  | { status: "error"; error: string };

/** Runs one cache command, keeping the screen's state in step. */
const run = async (
  call: () => Promise<CacheResult>,
  failedKey: string,
  success?: Message,
): Promise<void> => {
  usePreprocessCacheStore.setState({ message: { kind: "busy" } });
  const failed = (error: unknown) =>
    usePreprocessCacheStore.setState({
      message: {
        kind: "error",
        key: failedKey,
        detail: describeBackendError(error),
      },
    });
  try {
    const result = await call();
    if (result.status !== "ok") {
      failed(result.error);
      return;
    }
    usePreprocessCacheStore.setState({
      cache: result.data,
      message: success ? { kind: "success", ...success } : { kind: "idle" },
    });
  } catch (error) {
    failed(error);
  }
};

/** Reads whether the cache is on and its current size. */
export const loadPreprocessCache = (): Promise<void> =>
  run(() => commands.getPreprocessCacheStatus(), `${C}.loadFailed`);

/** Applies right away, for the next reads. */
export const setPreprocessCacheEnabled = (enabled: boolean): Promise<void> =>
  run(() => commands.setPreprocessCacheEnabled(enabled), `${C}.actionFailed`);

/** Matches the backend's error for a clear that left entries behind. */
const CLEAR_INCOMPLETE =
  /^preprocessing cache entries could not be deleted: (\d+)$/;

/**
 * Deletes every stored rewrite. When some entries could not be deleted,
 * says so (with how many are left) and shows the size that remains.
 */
export const clearPreprocessCache = async (): Promise<void> => {
  usePreprocessCacheStore.setState({ message: { kind: "busy" } });
  let error: unknown;
  try {
    const result = await commands.clearPreprocessCache();
    if (result.status === "ok") {
      usePreprocessCacheStore.setState({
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
    usePreprocessCacheStore.setState({
      message: {
        kind: "error",
        key: `${C}.actionFailed`,
        detail: describeBackendError(error),
      },
    });
    return;
  }
  const message: CacheMessage = {
    kind: "error",
    key: `${C}.clearIncomplete`,
    params: { count: incomplete[1] },
  };
  try {
    const status = await commands.getPreprocessCacheStatus();
    usePreprocessCacheStore.setState({
      ...(status.status === "ok" ? { cache: status.data } : {}),
      message,
    });
  } catch {
    usePreprocessCacheStore.setState({ message });
  }
};
