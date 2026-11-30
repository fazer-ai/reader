import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { commands, type Lang } from "@/bindings";
import { ToggleSwitch } from "../ui/ToggleSwitch";
import { useSettings } from "../../hooks/useSettings";
import { languageName } from "../../lib/readingLanguages";

interface TextNormalizerProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

/**
 * Spell out money, numbers, dates and acronyms, passage by passage, in the
 * languages the app has a normalizer for. The description names none of
 * them: the list sits behind the info icon, so a new normalizer changes no
 * translated sentence.
 */
export const TextNormalizer: React.FC<TextNormalizerProps> = React.memo(
  ({ descriptionMode = "inline", grouped = false }) => {
    const { t, i18n } = useTranslation();
    const { getSetting, updateSetting, isUpdating } = useSettings();
    const [languages, setLanguages] = useState<Lang[]>([]);

    useEffect(() => {
      commands
        .getNormalizerLanguages()
        .then(setLanguages)
        .catch(() => setLanguages([]));
    }, []);

    const enabled = getSetting("text_normalizer_enabled") ?? true;
    const names = languages
      .map((l) => languageName(l, i18n.language, false))
      .join(", ");

    return (
      <ToggleSwitch
        checked={enabled}
        onChange={(value) => updateSetting("text_normalizer_enabled", value)}
        isUpdating={isUpdating("text_normalizer_enabled")}
        label={t("settings.pronunciation.normalizer.title")}
        description={t("settings.pronunciation.normalizer.description")}
        info={
          names
            ? t("settings.pronunciation.normalizer.supported", {
                languages: names,
              })
            : undefined
        }
        infoLabel={t("settings.pronunciation.normalizer.supportedLabel")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      />
    );
  },
);
