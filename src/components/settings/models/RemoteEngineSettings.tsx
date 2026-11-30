import { useSettings } from "../../../hooks/useSettings";
import React, { useCallback, useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ask } from "@tauri-apps/plugin-dialog";
import { ChevronDown, Loader2, Server } from "lucide-react";
import { commands, type RemoteConfigView, type UiError } from "@/bindings";
import { useModelStore } from "@/stores/modelStore";
import Badge from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { Dropdown } from "../../ui/Dropdown";
import { Input } from "../../ui/Input";
import { Textarea } from "../../ui/Textarea";
import {
  type ApiKeyMode,
  type Message,
  type RemoteEngineFormState,
  formFromView,
  originOf,
  MAX_PCM_SAMPLE_RATE,
  MAX_TIMEOUT_SECS,
  MIN_PCM_SAMPLE_RATE,
  toInput,
  validateForm,
} from "./remoteEngineForm";
import {
  applyEnginePreset,
  ENGINE_PRESETS,
  presetForLanguage,
  matchEnginePreset,
} from "./remoteEnginePresets";
import {
  formatShutdown,
  retiredModel,
  retirementNotice,
  withShutdownDate,
} from "./retiredModels";
import { PresetPicker } from "../PresetPicker";

// Messages are kept as translation keys and translated at render time, so
// switching the app language neither loses them nor reloads the form.
// An error carries the backend's error as its own message (`detail`), shown
// in place of `{{error}}`.
type Status =
  | { kind: "idle" }
  | { kind: "busy"; action: "test" | "save" | "remove" }
  | ({ kind: "success" } & Message)
  | ({ kind: "error"; detail?: Message } & Message);

interface RemoteEngineSettingsProps {
  /** Start with the form open. */
  defaultOpen?: boolean;
  /** Called after the config is saved. */
  onSaved?: () => void;
}

const Field: React.FC<{
  id: string;
  label: string;
  hint?: string;
  children: React.ReactNode;
}> = ({ id, label, hint, children }) => (
  <div className="flex flex-col gap-1">
    <label htmlFor={id} className="text-sm font-medium">
      {label}
    </label>
    {children}
    {hint && <p className="text-xs text-text/50">{hint}</p>}
  </div>
);

const RE = "settings.models.remoteEngine";

/** Origin of an http(s) address as the backend binds keys, or `null`. */
const urlOrigin = (value: string): string | null => {
  try {
    const url = new URL(value.trim());
    return url.protocol === "http:" || url.protocol === "https:"
      ? originOf(url)
      : null;
  } catch {
    return null;
  }
};

/** The voice option that switches to typing the voice. */
const OTHER_VOICE = "\u0000other";

const isUiError = (value: unknown): value is UiError =>
  typeof value === "object" &&
  value !== null &&
  typeof (value as UiError).code === "string";

/** A backend error code as a translatable message. */
const describe = (error: unknown): Message =>
  isUiError(error)
    ? {
        key: `${RE}.backend.${error.code}`,
        params: Object.fromEntries(
          Object.entries(error.params).filter(
            (entry): entry is [string, string] => entry[1] !== undefined,
          ),
        ),
      }
    : { key: `${RE}.backend.internal`, params: { detail: String(error) } };

export const RemoteEngineSettings: React.FC<RemoteEngineSettingsProps> = ({
  defaultOpen = false,
  onSaved,
}) => {
  const { t, i18n } = useTranslation();
  const idPrefix = useId();
  const loadModels = useModelStore((state) => state.loadModels);
  const loadCurrentModel = useModelStore((state) => state.loadCurrentModel);
  const [open, setOpen] = useState(defaultOpen);
  // The form stays disabled until the saved config has been read, so a late
  // read never overwrites what the person typed.
  const [loaded, setLoaded] = useState(false);
  // The saved config could not be read: it can still be removed.
  const [unreadable, setUnreadable] = useState(false);
  const [saved, setSaved] = useState<RemoteConfigView | null>(null);
  const [form, setForm] = useState<RemoteEngineFormState>(formFromView(null));
  const [keyMode, setKeyMode] = useState<ApiKeyMode>("replace");
  const [newKey, setNewKey] = useState("");
  // Origin of the server the new key was typed for: the key is never sent
  // to another one without being typed again.
  const [newKeyOrigin, setNewKeyOrigin] = useState<string | null>(null);
  const [status, setStatus] = useState<Status>({ kind: "idle" });
  // The voice is typed instead of picked from the preset's list.
  const [typingVoice, setTypingVoice] = useState(false);
  // Switching between the list and typing replaces the focused control:
  // focus moves to the one that replaced it.
  const focusVoice = useRef(false);
  const switchVoiceMode = (typing: boolean) => {
    focusVoice.current = true;
    setTypingVoice(typing);
  };
  useEffect(() => {
    if (!focusVoice.current) return;
    focusVoice.current = false;
    document.getElementById(`${idPrefix}-voice`)?.focus();
  }, [typingVoice, idPrefix]);

  const applyView = useCallback((view: RemoteConfigView | null) => {
    setSaved(view);
    setUnreadable(false);
    setForm(formFromView(view));
    setKeyMode(view?.has_api_key ? "keep" : "replace");
    setNewKey("");
    setNewKeyOrigin(null);
  }, []);

  // Read once on mount; nothing here depends on the language.
  useEffect(() => {
    let cancelled = false;
    commands
      .getRemoteEngineConfig()
      .then((result) => {
        if (cancelled) return;
        if (result.status === "ok") {
          applyView(result.data);
        } else {
          setUnreadable(true);
          setStatus({
            kind: "error",
            key: `${RE}.loadFailed`,
            detail: describe(result.error),
          });
        }
      })
      .catch((err) => {
        if (cancelled) return;
        setUnreadable(true);
        setStatus({
          kind: "error",
          key: `${RE}.loadFailed`,
          detail: describe(err),
        });
      })
      .finally(() => {
        if (!cancelled) setLoaded(true);
      });
    return () => {
      cancelled = true;
    };
  }, [applyView]);

  const hasStoredKey = saved?.has_api_key ?? false;
  const storedKeyOrigin = hasStoredKey ? (saved?.api_key_origin ?? null) : null;
  const busy = status.kind === "busy" || !loaded;
  const fieldId = (name: string) => `${idPrefix}-${name}`;
  const input = () => toInput(form, hasStoredKey, keyMode, newKey);

  const { getSetting } = useSettings();
  const preset = matchEnginePreset(form);
  const retired = retiredModel(form.baseUrl, form.model);
  const voiceFromList = preset !== null && !typingVoice;

  const choosePreset = (id: string) => {
    const chosen = ENGINE_PRESETS.find((p) => p.id === id);
    if (!chosen) return;
    const lang = getSetting("primary_language") ?? "pt-BR";
    setForm((prev) => applyEnginePreset(prev, presetForLanguage(chosen, lang)));
    // A key typed for the previous service does not follow to this one.
    if (newKey !== "" && urlOrigin(chosen.baseUrl) !== newKeyOrigin) {
      setNewKey("");
      setNewKeyOrigin(null);
    }
    setTypingVoice(false);
    setStatus({ kind: "idle" });
  };

  const typeKey = (value: string) => {
    if (newKey.trim() === "") setNewKeyOrigin(urlOrigin(form.baseUrl));
    setNewKey(value);
  };

  const update =
    (key: keyof RemoteEngineFormState) =>
    (
      event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>,
    ): void => {
      setForm((prev) => ({ ...prev, [key]: event.target.value }));
    };

  const checkForm = (): boolean => {
    const error = validateForm(
      form,
      storedKeyOrigin,
      keyMode,
      newKey,
      newKeyOrigin,
    );
    if (error) {
      setStatus({ kind: "error", ...error });
      return false;
    }
    return true;
  };

  const failed = (key: string, error: unknown) =>
    setStatus({ kind: "error", key, detail: describe(error) });

  const handleTest = async () => {
    if (!checkForm()) return;
    setStatus({ kind: "busy", action: "test" });
    try {
      const result = await commands.testRemoteEngineConfig(
        input(),
        t(`${RE}.testPhrase`),
      );
      if (result.status === "ok") {
        setStatus({
          kind: "success",
          key: `${RE}.testSuccess`,
          params: {
            audio: result.data.audio_secs.toFixed(1),
            elapsed: (result.data.elapsed_ms / 1000).toFixed(1),
          },
        });
      } else {
        failed(`${RE}.testFailed`, result.error);
      }
    } catch (err) {
      failed(`${RE}.testFailed`, err);
    }
  };

  const handleSave = async () => {
    if (!checkForm()) return;
    setStatus({ kind: "busy", action: "save" });
    try {
      const result = await commands.saveRemoteEngineConfig(input());
      if (result.status === "ok") {
        applyView(result.data);
        await Promise.all([loadModels(), loadCurrentModel()]);
        setStatus({ kind: "success", key: `${RE}.saved` });
        onSaved?.();
      } else {
        failed(`${RE}.saveFailed`, result.error);
      }
    } catch (err) {
      failed(`${RE}.saveFailed`, err);
    }
  };

  const handleRemove = async () => {
    const confirmed = await ask(t(`${RE}.removeConfirm`), {
      title: t(`${RE}.removeTitle`),
      kind: "warning",
    });
    if (!confirmed) return;
    setStatus({ kind: "busy", action: "remove" });
    let error: unknown = null;
    try {
      const result = await commands.removeRemoteEngineConfig();
      if (result.status === "ok") {
        applyView(null);
        await Promise.all([loadModels(), loadCurrentModel()]);
        setStatus({ kind: "success", key: `${RE}.removed` });
        return;
      }
      error = result.error;
    } catch (err) {
      error = err;
    }
    // A removal can fail halfway: the server is already disabled and only a
    // key is left to delete. Show what was saved, not the old snapshot.
    try {
      const current = await commands.getRemoteEngineConfig();
      if (current.status === "ok") applyView(current.data);
    } catch {
      // Keep the form as it is; the error below still explains.
    }
    await Promise.all([loadModels(), loadCurrentModel()]);
    if (isUiError(error) && error.code === "keyDeleteFailed") {
      setStatus({ kind: "error", ...describe(error) });
    } else {
      failed(`${RE}.removeFailed`, error);
    }
  };

  const renderKeyField = () => {
    if (hasStoredKey && keyMode === "keep") {
      return (
        <div className="flex items-center gap-2 text-sm">
          <span className="text-text/70">
            {t("settings.models.remoteEngine.apiKeySaved", {
              origin: storedKeyOrigin ?? "",
            })}
          </span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => setKeyMode("replace")}
            disabled={busy}
          >
            {t("settings.models.remoteEngine.apiKeyChange")}
          </Button>
          <Button
            variant="danger-ghost"
            size="sm"
            onClick={() => setKeyMode("remove")}
            disabled={busy}
          >
            {t("settings.models.remoteEngine.apiKeyRemove")}
          </Button>
        </div>
      );
    }
    if (hasStoredKey && keyMode === "remove") {
      return (
        <div className="flex items-center gap-2 text-sm">
          <span className="text-text/70">
            {t("settings.models.remoteEngine.apiKeyWillBeRemoved")}
          </span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => setKeyMode("keep")}
            disabled={busy}
          >
            {t("settings.models.remoteEngine.apiKeyUndo")}
          </Button>
        </div>
      );
    }
    return (
      <div className="flex items-center gap-2">
        <Input
          id={fieldId("apiKey")}
          type="password"
          autoComplete="off"
          spellCheck={false}
          value={newKey}
          onChange={(e) => typeKey(e.target.value)}
          placeholder={
            hasStoredKey
              ? t("settings.models.remoteEngine.apiKeyNewPlaceholder")
              : t("settings.models.remoteEngine.apiKeyPlaceholder")
          }
          className="flex-1"
          disabled={busy}
        />
        {hasStoredKey && (
          <Button
            variant="secondary"
            size="sm"
            onClick={() => {
              setNewKey("");
              setKeyMode("keep");
            }}
            disabled={busy}
          >
            {t("settings.models.remoteEngine.apiKeyKeep")}
          </Button>
        )}
      </div>
    );
  };

  return (
    <div className="rounded-xl border-2 border-mid-gray/20">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        className="w-full flex items-center gap-3 px-4 py-3 text-left cursor-pointer"
      >
        <Server className="w-4 h-4 shrink-0 text-text/60" />
        <div className="flex-1 min-w-0">
          <div className="flex items-center gap-2 flex-wrap">
            <h3 className="text-base font-semibold">
              {t("settings.models.remoteEngine.title")}
            </h3>
            <Badge
              variant={
                saved && !saved.pending_removal ? "success" : "secondary"
              }
            >
              {saved?.pending_removal
                ? t("settings.models.remoteEngine.removalPendingBadge")
                : saved
                  ? t("settings.models.remoteEngine.configured")
                  : t("settings.models.remoteEngine.notConfigured")}
            </Badge>
          </div>
          <p className="text-sm text-text/60">
            {t("settings.models.remoteEngine.description")}
          </p>
        </div>
        <ChevronDown
          className={`w-4 h-4 shrink-0 transition-transform ${open ? "rotate-180" : ""}`}
        />
      </button>

      {open && (
        <div className="flex flex-col gap-3 px-4 pb-4 pt-1 border-t border-mid-gray/20">
          <p className="text-xs text-text/60 pt-2">
            {t("settings.models.remoteEngine.privacyNote")}
          </p>
          <PresetPicker
            presets={ENGINE_PRESETS}
            selectedId={preset?.id ?? null}
            onSelect={choosePreset}
            disabled={busy}
          />
          <Field
            id={fieldId("baseUrl")}
            label={t("settings.models.remoteEngine.baseUrl")}
            hint={t("settings.models.remoteEngine.baseUrlHint")}
          >
            <Input
              id={fieldId("baseUrl")}
              type="url"
              spellCheck={false}
              value={form.baseUrl}
              onChange={update("baseUrl")}
              placeholder="http://127.0.0.1:8765/v1"
              disabled={busy}
            />
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <Field
              id={fieldId("model")}
              label={t("settings.models.remoteEngine.model")}
            >
              <Input
                id={fieldId("model")}
                spellCheck={false}
                value={form.model}
                onChange={update("model")}
                disabled={busy}
              />
            </Field>
            <Field
              id={fieldId("voice")}
              label={t("settings.models.remoteEngine.voice")}
            >
              {voiceFromList ? (
                <Dropdown
                  id={fieldId("voice")}
                  options={[
                    // A voice typed earlier stays as it is until another
                    // one is picked.
                    ...(form.voice !== "" && !preset.voices.includes(form.voice)
                      ? [form.voice]
                      : []
                    )
                      .concat(preset.voices)
                      .map((voice) => ({ value: voice, label: voice })),
                    {
                      value: OTHER_VOICE,
                      label: t("settings.presets.voiceOther"),
                    },
                  ]}
                  selectedValue={form.voice}
                  onSelect={(value) => {
                    if (value === OTHER_VOICE) {
                      switchVoiceMode(true);
                    } else {
                      setForm((prev) => ({ ...prev, voice: value }));
                    }
                  }}
                  disabled={busy}
                />
              ) : (
                <div className="flex items-center gap-2">
                  <Input
                    id={fieldId("voice")}
                    spellCheck={false}
                    value={form.voice}
                    onChange={update("voice")}
                    className="flex-1"
                    disabled={busy}
                  />
                  {preset !== null && (
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => switchVoiceMode(false)}
                      disabled={busy}
                    >
                      {t("settings.presets.voiceList")}
                    </Button>
                  )}
                </div>
              )}
            </Field>
          </div>
          {retired && (
            <p className="text-sm text-yellow-500" role="status">
              {t(
                retirementNotice(retired) === "past"
                  ? `${RE}.modelRetired`
                  : `${RE}.modelRetiring`,
                {
                  model: retired.model,
                  date: formatShutdown(retired.shutdown, i18n.language),
                },
              )}
            </p>
          )}
          <Field
            id={fieldId("instructions")}
            label={t("settings.models.remoteEngine.instructions")}
            hint={t("settings.models.remoteEngine.instructionsHint")}
          >
            <Textarea
              id={fieldId("instructions")}
              value={form.instructions}
              onChange={update("instructions")}
              disabled={busy}
            />
          </Field>
          <Field
            id={fieldId("apiKey")}
            label={t("settings.models.remoteEngine.apiKey")}
            hint={t("settings.models.remoteEngine.apiKeyHint")}
          >
            {renderKeyField()}
          </Field>
          <Field
            id={fieldId("extraJson")}
            label={t("settings.models.remoteEngine.extraJson")}
            hint={t("settings.models.remoteEngine.extraJsonHint")}
          >
            <Textarea
              id={fieldId("extraJson")}
              variant="compact"
              spellCheck={false}
              value={form.extraJson}
              onChange={update("extraJson")}
              placeholder='{ "lang_code": "pt" }'
              className="font-mono"
              disabled={busy}
            />
          </Field>
          <Field
            id={fieldId("timeout")}
            label={t("settings.models.remoteEngine.timeout")}
          >
            <Input
              id={fieldId("timeout")}
              type="number"
              min={1}
              max={MAX_TIMEOUT_SECS}
              step={1}
              value={form.timeoutSecs}
              onChange={update("timeoutSecs")}
              className="w-28"
              disabled={busy}
            />
          </Field>
          <Field
            id={fieldId("responseFormat")}
            label={t(`${RE}.responseFormat`)}
            hint={t(`${RE}.responseFormatHint`)}
          >
            <Dropdown
              className="w-64"
              options={[
                { value: "pcm", label: t(`${RE}.formatPcm`) },
                { value: "wav", label: t(`${RE}.formatWav`) },
              ]}
              selectedValue={form.responseFormat}
              onSelect={(value) =>
                setForm((prev) => ({
                  ...prev,
                  responseFormat: value === "wav" ? "wav" : "pcm",
                }))
              }
              disabled={busy}
            />
          </Field>
          {form.responseFormat === "pcm" && (
            <Field
              id={fieldId("pcmSampleRate")}
              label={t(`${RE}.pcmSampleRate`)}
              hint={t(`${RE}.pcmSampleRateHint`)}
            >
              <Input
                id={fieldId("pcmSampleRate")}
                type="number"
                min={MIN_PCM_SAMPLE_RATE}
                max={MAX_PCM_SAMPLE_RATE}
                step={1}
                value={form.pcmSampleRate}
                onChange={update("pcmSampleRate")}
                className="w-32"
                disabled={busy}
              />
            </Field>
          )}

          {saved?.pending_removal ? (
            <p className="text-sm text-yellow-500" role="status">
              {t(`${RE}.pendingRemoval`)}
            </p>
          ) : (
            saved?.key_cleanup_pending && (
              <p className="text-sm text-yellow-500" role="status">
                {t(`${RE}.keyCleanupPending`)}
              </p>
            )
          )}
          {status.kind === "success" && (
            <p className="text-sm text-green-500" role="status">
              {t(status.key, status.params)}
            </p>
          )}
          {status.kind === "error" && (
            <p className="text-sm text-red-400 break-words" role="alert">
              {t(status.key, {
                ...status.params,
                error: status.detail
                  ? t(
                      status.detail.key,
                      withShutdownDate(status.detail.params, i18n.language),
                    )
                  : "",
              })}
            </p>
          )}

          <div className="flex items-center gap-2 pt-1">
            <Button variant="primary" onClick={handleSave} disabled={busy}>
              {status.kind === "busy" && status.action === "save" ? (
                <Loader2 className="w-4 h-4 animate-spin" />
              ) : (
                t("common.save")
              )}
            </Button>
            <Button variant="secondary" onClick={handleTest} disabled={busy}>
              {status.kind === "busy" && status.action === "test"
                ? t("settings.models.remoteEngine.testing")
                : t("settings.models.remoteEngine.test")}
            </Button>
            {(saved || unreadable) && (
              <Button
                variant="danger-ghost"
                onClick={handleRemove}
                disabled={busy}
                className="ml-auto"
              >
                {t("settings.models.remoteEngine.remove")}
              </Button>
            )}
          </div>
        </div>
      )}
    </div>
  );
};
