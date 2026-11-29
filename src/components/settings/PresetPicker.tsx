import React from "react";
import { useTranslation } from "react-i18next";

export interface PresetChoice {
  id: string;
  name: string;
  needsKey: boolean;
}

interface PresetPickerProps {
  presets: PresetChoice[];
  /** The preset the form points at, or `null` for a custom server. */
  selectedId: string | null;
  onSelect: (id: string) => void;
  /** Shown under a local preset: how to pick the model it runs. */
  localModelHint?: boolean;
  disabled?: boolean;
}

/**
 * Ready-made servers that fill the form, all but the key. Picking one
 * only changes the form: nothing is saved until the person saves.
 */
export const PresetPicker: React.FC<PresetPickerProps> = ({
  presets,
  selectedId,
  onSelect,
  localModelHint = false,
  disabled = false,
}) => {
  const { t } = useTranslation();
  const selected = presets.find((preset) => preset.id === selectedId) ?? null;
  const chip = (active: boolean) =>
    `px-3 py-1.5 text-sm rounded-lg border transition-colors ${
      active
        ? "border-logo-primary bg-logo-primary/15 font-semibold"
        : "border-mid-gray/40 hover:border-logo-primary hover:bg-logo-primary/10"
    } ${disabled ? "opacity-50 cursor-not-allowed" : "cursor-pointer"}`;

  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-sm font-medium">{t("settings.presets.label")}</span>
      <div
        role="radiogroup"
        aria-label={t("settings.presets.label")}
        className="flex flex-wrap gap-2"
      >
        {presets.map((preset) => (
          <button
            key={preset.id}
            type="button"
            role="radio"
            aria-checked={preset.id === selectedId}
            className={chip(preset.id === selectedId)}
            onClick={() => onSelect(preset.id)}
            disabled={disabled}
          >
            {preset.name}
          </button>
        ))}
        <span
          role="radio"
          aria-checked={selectedId === null}
          aria-disabled
          className={`${chip(selectedId === null)} cursor-default`}
        >
          {t("settings.presets.custom")}
        </span>
      </div>
      {selected && (
        <p className="text-xs text-text/60">
          {selected.needsKey
            ? t("settings.presets.needsKey")
            : [
                t("settings.presets.local", { name: selected.name }),
                localModelHint
                  ? t("settings.presets.localModel", { name: selected.name })
                  : "",
              ]
                .filter(Boolean)
                .join(" ")}
        </p>
      )}
    </div>
  );
};
