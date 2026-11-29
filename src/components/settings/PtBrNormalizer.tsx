import React from "react";
import { useTranslation } from "react-i18next";
import { ToggleSwitch } from "../ui/ToggleSwitch";
import { useSettings } from "../../hooks/useSettings";

interface PtBrNormalizerProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

/** Spell out money, numbers, dates and acronyms for pt-BR voices. */
export const PtBrNormalizer: React.FC<PtBrNormalizerProps> = React.memo(
  ({ descriptionMode = "inline", grouped = false }) => {
    const { t } = useTranslation();
    const { getSetting, updateSetting, isUpdating } = useSettings();

    const enabled = getSetting("pt_br_normalizer_enabled") ?? true;

    return (
      <ToggleSwitch
        checked={enabled}
        onChange={(value) => updateSetting("pt_br_normalizer_enabled", value)}
        isUpdating={isUpdating("pt_br_normalizer_enabled")}
        label={t("settings.pronunciation.ptBr.title")}
        description={t("settings.pronunciation.ptBr.description")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      />
    );
  },
);
