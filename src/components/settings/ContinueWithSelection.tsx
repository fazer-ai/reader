import React from "react";
import { useTranslation } from "react-i18next";
import { ToggleSwitch } from "../ui/ToggleSwitch";
import { useSettings } from "../../hooks/useSettings";
import { useOsType } from "../../hooks/useOsType";

interface ContinueWithSelectionProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

/** Off and locked on Windows, which has no clean selection read yet. */
export const ContinueWithSelection: React.FC<ContinueWithSelectionProps> =
  React.memo(({ descriptionMode = "tooltip", grouped = false }) => {
    const { t } = useTranslation();
    const { getSetting, updateSetting, isUpdating } = useSettings();
    const unsupported = useOsType() === "windows";

    const enabled = getSetting("tts_continue_with_selection") ?? true;

    return (
      <ToggleSwitch
        checked={enabled && !unsupported}
        onChange={(value) =>
          updateSetting("tts_continue_with_selection", value)
        }
        disabled={unsupported}
        isUpdating={isUpdating("tts_continue_with_selection")}
        label={t("settings.advanced.continueWithSelection.title")}
        description={
          unsupported
            ? t("settings.advanced.continueWithSelection.unavailable")
            : t("settings.advanced.continueWithSelection.description")
        }
        descriptionMode={descriptionMode}
        grouped={grouped}
        tooltipPosition="bottom"
      />
    );
  });
