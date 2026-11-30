import React from "react";
import { useTranslation } from "react-i18next";
import type { ForeignTextMode as Mode } from "@/bindings";
import { Dropdown } from "../ui/Dropdown";
import { SettingContainer } from "../ui/SettingContainer";
import { useSettings } from "../../hooks/useSettings";

interface ForeignTextModeProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

/** How a Brazilian Portuguese voice reads an English passage. */
export const ForeignTextMode: React.FC<ForeignTextModeProps> = React.memo(
  ({ descriptionMode = "inline", grouped = false }) => {
    const { t } = useTranslation();
    const { getSetting, updateSetting, isUpdating } = useSettings();

    const mode: Mode = getSetting("foreign_text_mode") ?? "english_voice";
    const options = [
      {
        value: "english_voice",
        label: t("settings.pronunciation.foreignText.englishVoice"),
      },
      {
        value: "same_voice",
        label: t("settings.pronunciation.foreignText.sameVoice"),
      },
    ];

    return (
      <div data-testid="foreign-text-mode">
        <SettingContainer
          title={t("settings.pronunciation.foreignText.title")}
          description={t("settings.pronunciation.foreignText.description")}
          descriptionMode={descriptionMode}
          grouped={grouped}
        >
          <Dropdown
            options={options}
            selectedValue={mode}
            onSelect={(value) =>
              updateSetting("foreign_text_mode", value as Mode)
            }
            disabled={isUpdating("foreign_text_mode")}
          />
        </SettingContainer>
      </div>
    );
  },
);

ForeignTextMode.displayName = "ForeignTextMode";
