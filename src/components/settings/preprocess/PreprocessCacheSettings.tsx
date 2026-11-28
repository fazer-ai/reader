import React, { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { Loader2 } from "lucide-react";
import { Button } from "../../ui/Button";
import { SettingsGroup } from "../../ui/SettingsGroup";
import { ToggleSwitch } from "../../ui/ToggleSwitch";
import {
  clearPreprocessCache,
  formatCacheSize,
  loadPreprocessCache,
  setPreprocessCacheEnabled,
  usePreprocessCacheStore,
} from "./preprocessCache";

const C = "settings.preprocess.cache";

/** The cache of LLM rewrites: on or off, current size, and clearing it. */
export const PreprocessCacheSettings: React.FC = () => {
  const { t, i18n } = useTranslation();
  const cache = usePreprocessCacheStore((s) => s.cache);
  const message = usePreprocessCacheStore((s) => s.message);
  const pending = usePreprocessCacheStore((s) => s.pending);

  // Read on every visit: reads in the meantime change the size.
  useEffect(() => {
    void loadPreprocessCache();
  }, []);

  const busy = pending > 0;
  const disabled = !cache || busy;

  return (
    <SettingsGroup title={t(`${C}.title`)} description={t(`${C}.description`)}>
      <ToggleSwitch
        checked={cache?.enabled ?? true}
        onChange={(enabled) => void setPreprocessCacheEnabled(enabled)}
        disabled={disabled}
        label={t(`${C}.enabled`)}
        description={t(`${C}.enabledDescription`)}
        descriptionMode="tooltip"
        grouped={true}
      />
      <div className="flex flex-col gap-2 px-4 py-3">
        <div className="flex flex-wrap items-center gap-3">
          <span
            className="text-sm text-text/70"
            data-testid="preprocess-cache-size"
          >
            {cache
              ? t(`${C}.size`, {
                  size: formatCacheSize(cache.size_bytes, i18n.language),
                })
              : t("common.loading")}
          </span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => void clearPreprocessCache()}
            disabled={disabled}
          >
            {busy ? <Loader2 className="w-4 h-4 animate-spin" /> : null}
            {t(`${C}.clear`)}
          </Button>
        </div>
        {message.kind === "success" && (
          <p className="text-sm text-green-500" role="status">
            {t(message.key, message.params)}
          </p>
        )}
        {message.kind === "error" && (
          <p className="text-sm text-red-400 break-words" role="alert">
            {t(message.key, {
              ...message.params,
              error: message.detail
                ? t(message.detail.key, message.detail.params)
                : "",
            })}
          </p>
        )}
      </div>
    </SettingsGroup>
  );
};
