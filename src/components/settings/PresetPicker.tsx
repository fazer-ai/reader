import React, { useRef } from "react";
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
  const buttons = useRef<(HTMLButtonElement | null)[]>([]);
  // One stop in the tab order, as with native radios: the checked preset,
  // or the first one while the server is custom.
  const tabStop = Math.max(
    0,
    presets.findIndex((preset) => preset.id === selectedId),
  );

  // Arrow keys move to the next or previous preset and pick it.
  const onKeyDown = (event: React.KeyboardEvent, index: number) => {
    const step =
      event.key === "ArrowRight" || event.key === "ArrowDown"
        ? 1
        : event.key === "ArrowLeft" || event.key === "ArrowUp"
          ? -1
          : 0;
    if (step === 0) return;
    event.preventDefault();
    const next = (index + step + presets.length) % presets.length;
    pick(presets[next].id);
    buttons.current[next]?.focus();
  };

  // Activating the checked preset again changes nothing: it would reset
  // what the person edited on top of it.
  const pick = (id: string) => {
    if (id !== selectedId) onSelect(id);
  };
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
        {presets.map((preset, index) => (
          <button
            key={preset.id}
            ref={(el) => {
              buttons.current[index] = el;
            }}
            type="button"
            role="radio"
            aria-checked={preset.id === selectedId}
            tabIndex={index === tabStop ? 0 : -1}
            className={chip(preset.id === selectedId)}
            onClick={() => pick(preset.id)}
            onKeyDown={(event) => onKeyDown(event, index)}
            disabled={disabled}
          >
            {preset.name}
          </button>
        ))}
        <span
          role="radio"
          aria-checked={selectedId === null}
          aria-disabled
          tabIndex={-1}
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
