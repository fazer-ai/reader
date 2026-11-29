import React, { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Loader2 } from "lucide-react";
import Badge from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { Input } from "../../ui/Input";
import { SettingsGroup } from "../../ui/SettingsGroup";
import { Textarea } from "../../ui/Textarea";
import { ToggleSwitch } from "../../ui/ToggleSwitch";
import { PreprocessCacheSettings } from "./PreprocessCacheSettings";
import { PresetPicker } from "../PresetPicker";
import {
  applyPreprocessPreset,
  matchPreprocessPreset,
  PREPROCESS_PRESETS,
} from "./preprocessPresets";
import {
  ALLOWED_EXTRA_PARAMS,
  type KeyDraft,
  type PreprocessFormState,
  editPrompt,
  keyOriginChanged,
  MAX_TIMEOUT_MS,
  MIN_TIMEOUT_MS,
  originOf,
  promptText,
  restoreDefaultPrompt,
  typedKeyOriginChanged,
  typeKey,
  confirmKeyOrigin,
  removeKey,
  undoRemove,
} from "./preprocessForm";
import {
  editPreprocessDraft,
  loadPreprocessDraft,
  savePreprocessDraft,
  usePreprocessStore,
} from "./preprocessStore";

const P = "settings.preprocess";

const Field: React.FC<{
  id: string;
  label: string;
  hint?: string;
  extra?: React.ReactNode;
  children: React.ReactNode;
}> = ({ id, label, hint, extra, children }) => (
  <div className="flex flex-col gap-1">
    <div className="flex items-center gap-2">
      <label htmlFor={id} className="text-sm font-medium">
        {label}
      </label>
      {extra}
    </div>
    {children}
    {hint && (
      <p id={`${id}-hint`} className="text-xs text-text/50">
        {hint}
      </p>
    )}
  </div>
);

const editForm = (patch: Partial<PreprocessFormState>) =>
  editPreprocessDraft((d) => ({ ...d, form: { ...d.form, ...patch } }));

const choosePreset = (id: string) => {
  const preset = PREPROCESS_PRESETS.find((p) => p.id === id);
  if (!preset) return;
  editPreprocessDraft((d) => ({
    ...d,
    form: applyPreprocessPreset(d.form, preset),
  }));
};

export const PreprocessSettings: React.FC = () => {
  const { t } = useTranslation();
  const idPrefix = useId();
  const draft = usePreprocessStore((s) => s.draft);
  const loading = usePreprocessStore((s) => s.loading);
  const status = usePreprocessStore((s) => s.status);

  // The key controls replace each other (Remove shows Undo, and so on):
  // after such a switch, focus goes to the first control of the new ones
  // instead of being lost with the button that was clicked.
  const keyFieldRef = useRef<HTMLDivElement>(null);
  const [keyFocusRequest, setKeyFocusRequest] = useState(0);
  useEffect(() => {
    if (keyFocusRequest === 0) return;
    keyFieldRef.current
      ?.querySelector<HTMLElement>(
        "button:not([disabled]), input:not([disabled])",
      )
      ?.focus();
  }, [keyFocusRequest]);
  const switchKeyControls = (change: (key: KeyDraft) => KeyDraft) => {
    editPreprocessDraft((d) => ({ ...d, key: change(d.key) }));
    setKeyFocusRequest((n) => n + 1);
  };

  // Reads the saved config unless a draft is already in memory. Nothing
  // here depends on the language.
  useEffect(() => {
    void loadPreprocessDraft();
  }, []);

  const saving = status.kind === "saving";
  // Fields stay disabled until the saved config has been read, so a late
  // read never overwrites what the person typed.
  const disabled = !draft || saving;
  const fieldId = (name: string) => `${idPrefix}-${name}`;
  const hintId = (name: string) => `${fieldId(name)}-hint`;

  const form = draft?.form ?? {
    enabled: false,
    baseUrl: "",
    model: "",
    systemPrompt: null,
    timeoutMs: "",
    extraParams: "",
  };
  const key = draft?.key ?? { mode: "replace", value: "", origin: null };
  const storedKeyOrigin = draft?.storedKeyOrigin ?? null;
  const defaultPrompt = draft?.defaultPrompt ?? "";
  const hasStoredKey = storedKeyOrigin !== null;
  const originChanged = keyOriginChanged(form, storedKeyOrigin);
  const currentOrigin = originOf(form.baseUrl);
  const typedKeyMoved =
    currentOrigin !== null && typedKeyOriginChanged(form, key);

  const typedKeyWarningId = fieldId("apiKeyMoved");
  const keyInput = (placeholder: string, describedBy: string[]) => (
    <Input
      id={fieldId("apiKey")}
      type="password"
      autoComplete="off"
      spellCheck={false}
      value={key.value}
      onChange={(e) => {
        // A typed key belongs to the origin it was typed for.
        const value = e.target.value;
        editPreprocessDraft((d) => ({
          ...d,
          key: typeKey(d.key, value, originOf(d.form.baseUrl)),
        }));
      }}
      placeholder={placeholder}
      aria-describedby={[
        ...describedBy,
        ...(typedKeyMoved ? [typedKeyWarningId] : []),
        hintId("apiKey"),
      ].join(" ")}
      className="flex-1"
      disabled={disabled}
    />
  );

  const typedKeyWarning = typedKeyMoved && (
    <div className="flex flex-wrap items-center gap-2">
      <p
        id={typedKeyWarningId}
        className="text-sm text-yellow-500"
        role="status"
        data-testid="preprocess-typed-key-moved"
      >
        {key.origin === null
          ? t(`${P}.apiKeyTypedBeforeUrl`)
          : t(`${P}.apiKeyTypedForOtherOrigin`, { origin: key.origin })}
      </p>
      <Button
        variant="secondary"
        size="sm"
        onClick={() =>
          editPreprocessDraft((d) => ({
            ...d,
            key: confirmKeyOrigin(d.key, originOf(d.form.baseUrl)),
          }))
        }
        disabled={disabled}
      >
        {t(`${P}.apiKeyUseHere`, { origin: currentOrigin ?? "" })}
      </Button>
    </div>
  );

  const renderKeyField = () => {
    if (hasStoredKey && key.mode === "remove") {
      return (
        <div className="flex items-center gap-2 text-sm">
          <span className="text-text/70">{t(`${P}.apiKeyWillBeRemoved`)}</span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => switchKeyControls(undoRemove)}
            disabled={disabled}
          >
            {t(`${P}.apiKeyUndo`)}
          </Button>
        </div>
      );
    }
    if (originChanged) {
      // The stored key stays with its origin: ask for a new one, or for an
      // explicit choice to go without.
      const warningId = fieldId("apiKeyOrigin");
      return (
        <div className="flex flex-col gap-2">
          <p
            id={warningId}
            className="text-sm text-yellow-500"
            role="status"
            data-testid="preprocess-key-origin-changed"
          >
            {t(`${P}.apiKeyOriginChanged`, { origin: storedKeyOrigin })}
          </p>
          <div className="flex items-center gap-2">
            {keyInput(t(`${P}.apiKeyNewPlaceholder`), [warningId])}
            <Button
              variant="secondary"
              size="sm"
              onClick={() => switchKeyControls(removeKey)}
              disabled={disabled}
            >
              {t(`${P}.apiKeyGoWithout`)}
            </Button>
          </div>
          {typedKeyWarning}
        </div>
      );
    }
    if (hasStoredKey && key.mode === "keep") {
      return (
        <div className="flex items-center gap-2 text-sm">
          <span className="text-text/70" data-testid="preprocess-key-saved">
            {t(`${P}.apiKeySaved`)}
          </span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() =>
              switchKeyControls((k) => ({ ...k, mode: "replace" }))
            }
            disabled={disabled}
          >
            {t(`${P}.apiKeyChange`)}
          </Button>
          <Button
            variant="danger-ghost"
            size="sm"
            onClick={() => switchKeyControls(removeKey)}
            disabled={disabled}
          >
            {t(`${P}.apiKeyRemove`)}
          </Button>
        </div>
      );
    }
    return (
      <div className="flex flex-col gap-2">
        <div className="flex items-center gap-2">
          {keyInput(
            hasStoredKey
              ? t(`${P}.apiKeyNewPlaceholder`)
              : t(`${P}.apiKeyPlaceholder`),
            [],
          )}
          {hasStoredKey && (
            <Button
              variant="secondary"
              size="sm"
              onClick={() =>
                switchKeyControls((k) => ({
                  ...k,
                  mode: "keep",
                  value: "",
                  origin: null,
                }))
              }
              disabled={disabled}
            >
              {t(`${P}.apiKeyKeep`)}
            </Button>
          )}
        </div>
        {typedKeyWarning}
      </div>
    );
  };

  const usingDefaultPrompt = form.systemPrompt === null;

  const errorMessage = status.kind === "error" && (
    <p className="text-sm text-red-400 break-words" role="alert">
      {t(status.key, {
        ...status.params,
        error: status.detail ? t(status.detail.key, status.detail.params) : "",
      })}
    </p>
  );

  // No config to edit (the read failed, or a save could not be read back):
  // show the error and a retry instead of fields that would not be current.
  if (!draft && !loading && status.kind === "error") {
    return (
      <div className="max-w-3xl w-full mx-auto space-y-6">
        <SettingsGroup title={t(`${P}.title`)} description={t(`${P}.intro`)}>
          <div
            className="flex flex-col gap-3 px-4 py-3"
            data-testid="preprocess-unavailable"
          >
            {errorMessage}
            <div>
              <Button
                variant="secondary"
                onClick={() => void loadPreprocessDraft()}
              >
                {t(`${P}.retry`)}
              </Button>
            </div>
          </div>
        </SettingsGroup>
      </div>
    );
  }

  return (
    <div className="max-w-3xl w-full mx-auto space-y-6">
      <SettingsGroup title={t(`${P}.title`)} description={t(`${P}.intro`)}>
        <ToggleSwitch
          checked={form.enabled}
          onChange={(enabled) => editForm({ enabled })}
          disabled={disabled}
          label={t(`${P}.enabled`)}
          description={t(`${P}.enabledDescription`)}
          descriptionMode="tooltip"
          grouped={true}
        />
        <div className="flex flex-col gap-3 px-4 py-3">
          <p className="text-xs text-text/60">{t(`${P}.privacyNote`)}</p>
          {loading && (
            <p
              className="flex items-center gap-2 text-sm text-text/60"
              role="status"
            >
              <Loader2 className="w-4 h-4 animate-spin" />
              {t("common.loading")}
            </p>
          )}
          <PresetPicker
            presets={PREPROCESS_PRESETS}
            selectedId={matchPreprocessPreset(form)?.id ?? null}
            onSelect={choosePreset}
            localModelHint
            disabled={disabled}
          />
          <Field
            id={fieldId("baseUrl")}
            label={t(`${P}.baseUrl`)}
            hint={t(`${P}.baseUrlHint`)}
          >
            <Input
              id={fieldId("baseUrl")}
              type="url"
              spellCheck={false}
              value={form.baseUrl}
              onChange={(e) => editForm({ baseUrl: e.target.value })}
              placeholder="http://127.0.0.1:11434/v1"
              aria-describedby={hintId("baseUrl")}
              disabled={disabled}
            />
          </Field>
          <Field
            id={fieldId("model")}
            label={t(`${P}.model`)}
            hint={t(`${P}.modelHint`)}
          >
            <Input
              id={fieldId("model")}
              spellCheck={false}
              value={form.model}
              onChange={(e) => editForm({ model: e.target.value })}
              aria-describedby={hintId("model")}
              disabled={disabled}
            />
          </Field>
          <Field
            id={fieldId("apiKey")}
            label={t(`${P}.apiKey`)}
            hint={t(`${P}.apiKeyHint`)}
          >
            <div ref={keyFieldRef}>{renderKeyField()}</div>
          </Field>
          <Field
            id={fieldId("systemPrompt")}
            label={t(`${P}.systemPrompt`)}
            hint={
              draft?.defaultPromptFailed
                ? t(`${P}.defaultPromptFailed`)
                : t(`${P}.systemPromptHint`)
            }
            extra={
              usingDefaultPrompt ? (
                <Badge variant="secondary">
                  {t(`${P}.defaultPromptBadge`)}
                </Badge>
              ) : (
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() =>
                    editPreprocessDraft((d) => ({
                      ...d,
                      form: restoreDefaultPrompt(d.form),
                    }))
                  }
                  disabled={disabled}
                  className="ml-auto"
                >
                  {t(`${P}.restoreDefaultPrompt`)}
                </Button>
              )
            }
          >
            <Textarea
              id={fieldId("systemPrompt")}
              value={promptText(form, defaultPrompt)}
              onChange={(e) => {
                const text = e.target.value;
                editPreprocessDraft((d) => ({
                  ...d,
                  form: editPrompt(d.form, text, d.defaultPrompt),
                }));
              }}
              aria-describedby={hintId("systemPrompt")}
              className="min-h-[200px] font-mono"
              disabled={disabled}
            />
          </Field>
          <Field
            id={fieldId("timeout")}
            label={t(`${P}.timeout`)}
            hint={t(`${P}.timeoutHint`, {
              min: String(MIN_TIMEOUT_MS),
              max: String(MAX_TIMEOUT_MS),
            })}
          >
            <Input
              id={fieldId("timeout")}
              type="number"
              min={MIN_TIMEOUT_MS}
              max={MAX_TIMEOUT_MS}
              step={1}
              value={form.timeoutMs}
              onChange={(e) => editForm({ timeoutMs: e.target.value })}
              aria-describedby={hintId("timeout")}
              className="w-32"
              disabled={disabled}
            />
          </Field>
          <Field
            id={fieldId("extraParams")}
            label={t(`${P}.extraParams`)}
            hint={t(`${P}.extraParamsHint`, {
              keys: ALLOWED_EXTRA_PARAMS.join(", "),
            })}
          >
            <Textarea
              id={fieldId("extraParams")}
              value={form.extraParams}
              onChange={(e) => editForm({ extraParams: e.target.value })}
              aria-describedby={hintId("extraParams")}
              placeholder='{"reasoning_effort": "none"}'
              className="min-h-[72px] font-mono"
              disabled={disabled}
            />
          </Field>

          {status.kind === "success" && (
            <p className="text-sm text-green-500" role="status">
              {t(status.key, status.params)}
            </p>
          )}
          {errorMessage}

          <div className="flex items-center gap-2 pt-1">
            <Button
              variant="primary"
              onClick={() => void savePreprocessDraft()}
              disabled={disabled}
            >
              {saving ? (
                <Loader2 className="w-4 h-4 animate-spin" />
              ) : (
                t("common.save")
              )}
            </Button>
          </div>
        </div>
      </SettingsGroup>
      <PreprocessCacheSettings />
    </div>
  );
};
