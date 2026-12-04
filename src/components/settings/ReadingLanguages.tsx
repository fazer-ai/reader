import { listen } from "@tauri-apps/api/event";
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { commands, type Lang, type LanguageVoiceList } from "@/bindings";
import { SettingsGroup } from "../ui/SettingsGroup";
import { SettingContainer } from "../ui/SettingContainer";
import { Dropdown, type DropdownOption } from "../ui/Dropdown";
import { Alert } from "../ui/Alert";
import { Button } from "../ui/Button";
import { useSettings } from "../../hooks/useSettings";
import { useModelStore } from "../../stores/modelStore";
import {
  READING_LANGUAGES,
  detectedApart,
  languageName,
  macVoiceParts,
  voiceParts,
} from "../../lib/readingLanguages";

const AUTO = "__auto__";
const NONE = "__none__";

/**
 * The languages a read speaks: a main one and an optional second one, each
 * with its own voice when the model is Kokoro or the Mac voices. The app
 * detects, passage by passage, which of the two a text is in.
 */
export const ReadingLanguages: React.FC = () => {
  const { t, i18n } = useTranslation();
  const { getSetting, updateSetting, refreshSettings, isUpdating } =
    useSettings();
  const { currentModel, models } = useModelStore();
  const model = models.find((m) => m.id === currentModel);
  const isMac = model?.engine_type === "AppleSystem";
  // Kokoro and the Mac voices have voices of each language.
  const isKokoro = model?.engine_type === "Kokoro" || isMac;
  const [voices, setVoices] = useState<LanguageVoiceList[] | null>(null);
  // While a language changes, its voice is reset on the Rust side: every
  // control waits until the settings are read back.
  const [changing, setChanging] = useState(false);

  const loadVoices = useCallback(async () => {
    if (!isKokoro) {
      setVoices(null);
      return;
    }
    try {
      const result = await commands.getVoicesByLanguage();
      setVoices(result.status === "ok" ? result.data : null);
    } catch {
      setVoices(null);
    }
  }, [isKokoro]);

  const primary: Lang = getSetting("primary_language") ?? "pt-BR";
  const secondary: Lang | null = getSetting("secondary_language") ?? null;

  // A language the model does not read takes the voices of the model that
  // reads it next to it, which loads after a language change.
  useEffect(() => {
    void loadVoices();
  }, [loadVoices, currentModel, primary, secondary]);

  // A Mac voice downloaded in System Settings shows up when the window
  // comes back to the front.
  useEffect(() => {
    if (!isMac) return;
    const onFocus = () => void loadVoices();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [isMac, loadVoices]);

  useEffect(() => {
    const unlisten = listen("companion-model-changed", () => {
      void loadVoices();
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [loadVoices]);
  const name = (lang: Lang) => languageName(lang, i18n.language, false);

  const voicesOf = (lang: Lang) =>
    voices?.find((v) => v.language === lang)?.voices ?? [];

  const voiceOptions = (lang: Lang): DropdownOption[] => [
    { value: AUTO, label: t("settings.languages.voice.auto") },
    ...voicesOf(lang).map((voice) => {
      const mac = macVoiceParts(voice);
      if (mac) {
        return {
          value: voice,
          label: `${mac.name} (${t(`settings.languages.macVoices.quality.${mac.quality}`)})`,
        };
      }
      const { name: voiceName, gender } = voiceParts(voice);
      return {
        value: voice,
        label: gender
          ? `${voiceName} (${t(`settings.languages.voice.${gender}`)})`
          : voiceName,
      };
    }),
  ];

  const languageOptions = useMemo(
    () =>
      READING_LANGUAGES.map((lang) => ({
        value: lang,
        label: languageName(lang, i18n.language),
      })),
    [i18n.language],
  );

  const secondaryOptions: DropdownOption[] = [
    { value: NONE, label: t("settings.languages.secondary.none") },
    ...languageOptions.filter((o) => detectedApart(o.value, primary)),
  ];

  // Changing a language resets its voice (and may drop the second language)
  // on the Rust side: read the settings back.
  const changeLanguage = async (
    key: "primary_language" | "secondary_language",
    value: Lang | null,
  ) => {
    setChanging(true);
    try {
      await updateSetting(key, value as never);
      await refreshSettings();
    } finally {
      setChanging(false);
    }
  };

  const withoutVoice = (lang: Lang) =>
    isKokoro && voices !== null && voicesOf(lang).length === 0;

  // On the Mac, a read language with only the basic voices installed: the
  // better ones are a free download in the system settings.
  const onlyBasicMacVoices = (lang: Lang) =>
    isMac &&
    voicesOf(lang).length > 0 &&
    voicesOf(lang).every((v) => macVoiceParts(v)?.quality === "default");

  // The saved voice as one of the listed options: a Mac voice by its
  // identifier (its name follows the system language), and a voice the list
  // lacks (one of another model) as Automatic, which is what reads.
  const shownVoice = (lang: Lang, saved: string | null | undefined) => {
    if (!saved) return AUTO;
    const key = (voice: string) => {
      const parts = voice.split(":");
      return voice.startsWith("apple:") && parts.length >= 4 ? parts[3] : voice;
    };
    return voicesOf(lang).find((v) => key(v) === key(saved)) ?? AUTO;
  };

  const openMacVoiceSettings = () => {
    void commands.openMacVoiceSettings();
  };

  return (
    <SettingsGroup
      title={t("settings.languages.title")}
      description={t("settings.languages.description")}
    >
      <SettingContainer
        title={t("settings.languages.primary.title")}
        description={t("settings.languages.primary.description")}
        descriptionMode="tooltip"
        grouped={true}
      >
        <Dropdown
          id="primary-language"
          options={languageOptions}
          selectedValue={primary}
          onSelect={(value) =>
            void changeLanguage("primary_language", value as Lang)
          }
          disabled={changing || isUpdating("primary_language")}
        />
      </SettingContainer>
      {isKokoro && (
        <SettingContainer
          title={t("settings.languages.voice.title", {
            language: name(primary),
          })}
          description={t("settings.languages.voice.description")}
          descriptionMode="tooltip"
          grouped={true}
        >
          <Dropdown
            id="primary-voice"
            options={voiceOptions(primary)}
            selectedValue={shownVoice(primary, getSetting("primary_voice"))}
            onSelect={(value) =>
              void updateSetting("primary_voice", value === AUTO ? null : value)
            }
            onRefresh={loadVoices}
            disabled={changing || isUpdating("primary_voice")}
          />
        </SettingContainer>
      )}
      <SettingContainer
        title={t("settings.languages.secondary.title")}
        description={t("settings.languages.secondary.description")}
        descriptionMode="tooltip"
        grouped={true}
      >
        <Dropdown
          id="secondary-language"
          options={secondaryOptions}
          selectedValue={secondary ?? NONE}
          onSelect={(value) =>
            void changeLanguage(
              "secondary_language",
              value === NONE ? null : (value as Lang),
            )
          }
          disabled={changing || isUpdating("secondary_language")}
        />
      </SettingContainer>
      {isKokoro && secondary && (
        <SettingContainer
          title={t("settings.languages.voice.title", {
            language: name(secondary),
          })}
          description={t("settings.languages.voice.description")}
          descriptionMode="tooltip"
          grouped={true}
        >
          <Dropdown
            id="secondary-voice"
            options={voiceOptions(secondary)}
            selectedValue={shownVoice(secondary, getSetting("secondary_voice"))}
            onSelect={(value) =>
              void updateSetting(
                "secondary_voice",
                value === AUTO ? null : value,
              )
            }
            onRefresh={loadVoices}
            disabled={changing || isUpdating("secondary_voice")}
          />
        </SettingContainer>
      )}
      {[primary, secondary]
        .filter((lang): lang is Lang => lang !== null && withoutVoice(lang))
        .map((lang) => (
          <div key={lang} className="px-4 py-2">
            <Alert variant="warning" contained={true}>
              {isMac
                ? t("settings.languages.macVoices.missing", {
                    language: name(lang),
                  })
                : t("settings.languages.noVoice", {
                    language: name(lang),
                    model: model?.name ?? "",
                  })}
            </Alert>
          </div>
        ))}
      {isMac &&
        [primary, secondary]
          .filter(
            (lang): lang is Lang => lang !== null && onlyBasicMacVoices(lang),
          )
          .map((lang) => (
            <div key={`mac-${lang}`} className="px-4 py-2">
              <Alert variant="info" contained={true}>
                {t("settings.languages.macVoices.better", {
                  language: name(lang),
                })}
              </Alert>
            </div>
          ))}
      {isMac &&
        [primary, secondary].some(
          (lang) =>
            lang !== null && (onlyBasicMacVoices(lang) || withoutVoice(lang)),
        ) && (
          <div className="px-4 py-2">
            <Button
              variant="secondary"
              size="sm"
              onClick={openMacVoiceSettings}
            >
              {t("settings.languages.macVoices.open")}
            </Button>
          </div>
        )}
      {model && !isKokoro && (
        <p className="px-4 py-2 text-xs text-mid-gray">
          {t("settings.languages.serverVoice")}
        </p>
      )}
    </SettingsGroup>
  );
};
