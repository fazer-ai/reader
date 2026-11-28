import React, { useCallback, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Loader2 } from "lucide-react";
import { commands, type LlmPreprocessStatus } from "@/bindings";
import Badge from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { Input } from "../../ui/Input";
import { SettingsGroup } from "../../ui/SettingsGroup";
import { Textarea } from "../../ui/Textarea";
import { ToggleSwitch } from "../../ui/ToggleSwitch";
import {
  type ApiKeyMode,
  type Message,
  type PreprocessFormState,
  apiKeyPayload,
  describeBackendError,
  editPrompt,
  formFromSettings,
  keyAction,
  keyOriginChanged,
  MAX_TIMEOUT_MS,
  MIN_TIMEOUT_MS,
  promptText,
  restoreDefaultPrompt,
  storedKeyOriginOf,
  toSettings,
  validateForm,
  DEFAULT_TIMEOUT_MS,
} from "./preprocessForm";

// Messages are kept as translation keys and translated at render time, so
// switching the app language neither loses them nor reloads the form.
// An error may carry the backend's error (`detail`), shown as `{{error}}`.
type Status =
  | { kind: "idle" }
  | { kind: "saving" }
  | ({ kind: "success" } & Message)
  | ({ kind: "error"; detail?: Message } & Message);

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
    {hint && <p className="text-xs text-text/50">{hint}</p>}
  </div>
);

const emptyForm: PreprocessFormState = formFromSettings({
  timeout_ms: DEFAULT_TIMEOUT_MS,
});

export const PreprocessSettings: React.FC = () => {
  const { t } = useTranslation();
  const idPrefix = useId();
  // Fields stay disabled until the saved config has been read, so a late
  // read never overwrites what the person typed.
  const [loaded, setLoaded] = useState(false);
  // The saved config could not be read: saving would overwrite it blindly.
  const [loadFailed, setLoadFailed] = useState(false);
  // Origin the stored key is bound to, `null` when there is no key.
  const [storedKeyOrigin, setStoredKeyOrigin] = useState<string | null>(null);
  const [defaultPrompt, setDefaultPrompt] = useState("");
  const [defaultPromptFailed, setDefaultPromptFailed] = useState(false);
  const [form, setForm] = useState<PreprocessFormState>(emptyForm);
  const [keyMode, setKeyMode] = useState<ApiKeyMode>("replace");
  const [newKey, setNewKey] = useState("");
  const [status, setStatus] = useState<Status>({ kind: "idle" });

  const applyStatus = useCallback((view: LlmPreprocessStatus) => {
    setForm(formFromSettings(view.settings));
    setStoredKeyOrigin(
      storedKeyOriginOf(view.settings.base_url ?? "", view.has_api_key),
    );
    setKeyMode(view.has_api_key ? "keep" : "replace");
    setNewKey("");
  }, []);

  // Read once on mount. Nothing here depends on the language.
  useEffect(() => {
    let cancelled = false;
    Promise.allSettled([
      commands.getLlmPreprocessSettings(),
      commands.getDefaultLlmPreprocessPrompt(),
    ]).then(([settings, prompt]) => {
      if (cancelled) return;
      if (prompt.status === "fulfilled") {
        setDefaultPrompt(prompt.value);
      } else {
        setDefaultPromptFailed(true);
      }
      if (settings.status === "fulfilled") {
        applyStatus(settings.value);
      } else {
        setLoadFailed(true);
        setStatus({
          kind: "error",
          key: `${P}.loadFailed`,
          detail: describeBackendError(settings.reason),
        });
      }
      setLoaded(true);
    });
    return () => {
      cancelled = true;
    };
  }, [applyStatus]);

  const hasStoredKey = storedKeyOrigin !== null;
  const originChanged = keyOriginChanged(form, storedKeyOrigin);
  const saving = status.kind === "saving";
  const disabled = !loaded || loadFailed || saving;
  const fieldId = (name: string) => `${idPrefix}-${name}`;

  const update =
    (key: "baseUrl" | "model" | "timeoutMs") =>
    (event: React.ChangeEvent<HTMLInputElement>): void => {
      const value = event.target.value;
      setForm((prev) => ({ ...prev, [key]: value }));
    };

  const handleSave = async () => {
    const error = validateForm(form, storedKeyOrigin, keyMode, newKey);
    if (error) {
      setStatus({ kind: "error", ...error });
      return;
    }
    setStatus({ kind: "saving" });
    try {
      const result = await commands.setLlmPreprocessSettings(
        toSettings(form),
        apiKeyPayload(keyAction(form, storedKeyOrigin, keyMode, newKey)),
      );
      if (result.status !== "ok") {
        setStatus({
          kind: "error",
          key: `${P}.saveFailed`,
          detail: describeBackendError(result.error),
        });
        return;
      }
    } catch (err) {
      setStatus({
        kind: "error",
        key: `${P}.saveFailed`,
        detail: describeBackendError(err),
      });
      return;
    }
    try {
      applyStatus(await commands.getLlmPreprocessSettings());
      setStatus({ kind: "success", key: `${P}.saved` });
    } catch (err) {
      // Saved, but the screen could not confirm it: say so instead of
      // showing a stale form as if it were current.
      setLoadFailed(true);
      setStatus({
        kind: "error",
        key: `${P}.reloadFailed`,
        detail: describeBackendError(err),
      });
    }
  };

  const keyInput = (placeholder: string) => (
    <Input
      id={fieldId("apiKey")}
      type="password"
      autoComplete="off"
      spellCheck={false}
      value={newKey}
      onChange={(e) => {
        setNewKey(e.target.value);
        setKeyMode("replace");
      }}
      placeholder={placeholder}
      className="flex-1"
      disabled={disabled}
    />
  );

  const renderKeyField = () => {
    if (hasStoredKey && keyMode === "remove") {
      return (
        <div className="flex items-center gap-2 text-sm">
          <span className="text-text/70">{t(`${P}.apiKeyWillBeRemoved`)}</span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => setKeyMode("keep")}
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
      return (
        <div className="flex flex-col gap-2">
          <p
            className="text-sm text-yellow-500"
            role="status"
            data-testid="preprocess-key-origin-changed"
          >
            {t(`${P}.apiKeyOriginChanged`, { origin: storedKeyOrigin })}
          </p>
          <div className="flex items-center gap-2">
            {keyInput(t(`${P}.apiKeyNewPlaceholder`))}
            <Button
              variant="secondary"
              size="sm"
              onClick={() => {
                setNewKey("");
                setKeyMode("remove");
              }}
              disabled={disabled}
            >
              {t(`${P}.apiKeyGoWithout`)}
            </Button>
          </div>
        </div>
      );
    }
    if (hasStoredKey && keyMode === "keep") {
      return (
        <div className="flex items-center gap-2 text-sm">
          <span className="text-text/70" data-testid="preprocess-key-saved">
            {t(`${P}.apiKeySaved`)}
          </span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => setKeyMode("replace")}
            disabled={disabled}
          >
            {t(`${P}.apiKeyChange`)}
          </Button>
          <Button
            variant="danger-ghost"
            size="sm"
            onClick={() => setKeyMode("remove")}
            disabled={disabled}
          >
            {t(`${P}.apiKeyRemove`)}
          </Button>
        </div>
      );
    }
    return (
      <div className="flex items-center gap-2">
        {keyInput(
          hasStoredKey
            ? t(`${P}.apiKeyNewPlaceholder`)
            : t(`${P}.apiKeyPlaceholder`),
        )}
        {hasStoredKey && (
          <Button
            variant="secondary"
            size="sm"
            onClick={() => {
              setNewKey("");
              setKeyMode("keep");
            }}
            disabled={disabled}
          >
            {t(`${P}.apiKeyKeep`)}
          </Button>
        )}
      </div>
    );
  };

  const usingDefaultPrompt = form.systemPrompt === null;

  return (
    <div className="max-w-3xl w-full mx-auto space-y-6">
      <SettingsGroup title={t(`${P}.title`)} description={t(`${P}.intro`)}>
        <ToggleSwitch
          checked={form.enabled}
          onChange={(enabled) => setForm((prev) => ({ ...prev, enabled }))}
          disabled={disabled}
          label={t(`${P}.enabled`)}
          description={t(`${P}.enabledDescription`)}
          descriptionMode="tooltip"
          grouped={true}
        />
        <div className="flex flex-col gap-3 px-4 py-3">
          <p className="text-xs text-text/60">{t(`${P}.privacyNote`)}</p>
          {!loaded && (
            <p
              className="flex items-center gap-2 text-sm text-text/60"
              role="status"
            >
              <Loader2 className="w-4 h-4 animate-spin" />
              {t("common.loading")}
            </p>
          )}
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
              onChange={update("baseUrl")}
              placeholder="http://127.0.0.1:11434/v1"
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
              onChange={update("model")}
              disabled={disabled}
            />
          </Field>
          <Field
            id={fieldId("apiKey")}
            label={t(`${P}.apiKey`)}
            hint={t(`${P}.apiKeyHint`)}
          >
            {renderKeyField()}
          </Field>
          <Field
            id={fieldId("systemPrompt")}
            label={t(`${P}.systemPrompt`)}
            hint={
              defaultPromptFailed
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
                  onClick={() => setForm((prev) => restoreDefaultPrompt(prev))}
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
                setForm((prev) => editPrompt(prev, text, defaultPrompt));
              }}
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
              step={100}
              value={form.timeoutMs}
              onChange={update("timeoutMs")}
              className="w-32"
              disabled={disabled}
            />
          </Field>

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
                  ? t(status.detail.key, status.detail.params)
                  : "",
              })}
            </p>
          )}

          <div className="flex items-center gap-2 pt-1">
            <Button variant="primary" onClick={handleSave} disabled={disabled}>
              {saving ? (
                <Loader2 className="w-4 h-4 animate-spin" />
              ) : (
                t("common.save")
              )}
            </Button>
          </div>
        </div>
      </SettingsGroup>
    </div>
  );
};
