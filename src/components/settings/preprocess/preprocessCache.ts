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
  | ({ kind: "error"; detail: Message } & Message);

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

export const clearPreprocessCache = (): Promise<void> =>
  run(() => commands.clearPreprocessCache(), `${C}.actionFailed`, {
    key: `${C}.cleared`,
  });
