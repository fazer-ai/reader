import React, { useCallback, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { ask } from "@tauri-apps/plugin-dialog";
import { ChevronDown, Loader2, Server } from "lucide-react";
import { commands, type RemoteConfigView } from "@/bindings";
import { useModelStore } from "@/stores/modelStore";
import Badge from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { Input } from "../../ui/Input";
import { Textarea } from "../../ui/Textarea";
import {
  type ApiKeyMode,
  type RemoteEngineFormState,
  formFromView,
  MAX_TIMEOUT_SECS,
  toInput,
  validateForm,
} from "./remoteEngineForm";

type Status =
  | { kind: "idle" }
  | { kind: "busy"; action: "test" | "save" | "remove" }
  | { kind: "success"; message: string }
  | { kind: "error"; message: string };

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

export const RemoteEngineSettings: React.FC<RemoteEngineSettingsProps> = ({
  defaultOpen = false,
  onSaved,
}) => {
  const { t } = useTranslation();
  const idPrefix = useId();
  const loadModels = useModelStore((state) => state.loadModels);
  const loadCurrentModel = useModelStore((state) => state.loadCurrentModel);
  const [open, setOpen] = useState(defaultOpen);
  const [saved, setSaved] = useState<RemoteConfigView | null>(null);
  const [form, setForm] = useState<RemoteEngineFormState>(formFromView(null));
  const [keyMode, setKeyMode] = useState<ApiKeyMode>("replace");
  const [newKey, setNewKey] = useState("");
  const [status, setStatus] = useState<Status>({ kind: "idle" });

  const applyView = useCallback((view: RemoteConfigView | null) => {
    setSaved(view);
    setForm(formFromView(view));
    setKeyMode(view?.has_api_key ? "keep" : "replace");
    setNewKey("");
  }, []);

  useEffect(() => {
    commands
      .getRemoteEngineConfig()
      .then((result) => {
        if (result.status === "ok") {
          applyView(result.data);
        } else {
          setStatus({
            kind: "error",
            message: t("settings.models.remoteEngine.loadFailed", {
              error: result.error,
            }),
          });
        }
      })
      .catch((err) => console.error("Failed to read remote engine:", err));
  }, [applyView, t]);

  const hasStoredKey = saved?.has_api_key ?? false;
  const busy = status.kind === "busy";
  const fieldId = (name: string) => `${idPrefix}-${name}`;

  const update =
    (key: keyof RemoteEngineFormState) =>
    (
      event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>,
    ): void => {
      setForm((prev) => ({ ...prev, [key]: event.target.value }));
    };

  const checkForm = (): boolean => {
    const error = validateForm(form, hasStoredKey, keyMode, newKey);
    if (error) {
      setStatus({ kind: "error", message: t(error) });
      return false;
    }
    return true;
  };

  const handleTest = async () => {
    if (!checkForm()) return;
    setStatus({ kind: "busy", action: "test" });
    try {
      const result = await commands.testRemoteEngineConfig(
        toInput(form, keyMode, newKey),
        t("settings.models.remoteEngine.testPhrase"),
      );
      if (result.status === "ok") {
        setStatus({
          kind: "success",
          message: t("settings.models.remoteEngine.testSuccess", {
            audio: result.data.audio_secs.toFixed(1),
            elapsed: (result.data.elapsed_ms / 1000).toFixed(1),
          }),
        });
      } else {
        setStatus({
          kind: "error",
          message: t("settings.models.remoteEngine.testFailed", {
            error: result.error,
          }),
        });
      }
    } catch (err) {
      setStatus({
        kind: "error",
        message: t("settings.models.remoteEngine.testFailed", {
          error: String(err),
        }),
      });
    }
  };

  const handleSave = async () => {
    if (!checkForm()) return;
    setStatus({ kind: "busy", action: "save" });
    try {
      const result = await commands.saveRemoteEngineConfig(
        toInput(form, keyMode, newKey),
      );
      if (result.status === "ok") {
        applyView(result.data);
        await Promise.all([loadModels(), loadCurrentModel()]);
        setStatus({
          kind: "success",
          message: t("settings.models.remoteEngine.saved"),
        });
        onSaved?.();
      } else {
        setStatus({
          kind: "error",
          message: t("settings.models.remoteEngine.saveFailed", {
            error: result.error,
          }),
        });
      }
    } catch (err) {
      setStatus({
        kind: "error",
        message: t("settings.models.remoteEngine.saveFailed", {
          error: String(err),
        }),
      });
    }
  };

  const handleRemove = async () => {
    const confirmed = await ask(
      t("settings.models.remoteEngine.removeConfirm"),
      {
        title: t("settings.models.remoteEngine.removeTitle"),
        kind: "warning",
      },
    );
    if (!confirmed) return;
    setStatus({ kind: "busy", action: "remove" });
    try {
      const result = await commands.removeRemoteEngineConfig();
      if (result.status === "ok") {
        applyView(null);
        await Promise.all([loadModels(), loadCurrentModel()]);
        setStatus({
          kind: "success",
          message: t("settings.models.remoteEngine.removed"),
        });
      } else {
        setStatus({
          kind: "error",
          message: t("settings.models.remoteEngine.removeFailed", {
            error: result.error,
          }),
        });
      }
    } catch (err) {
      setStatus({
        kind: "error",
        message: t("settings.models.remoteEngine.removeFailed", {
          error: String(err),
        }),
      });
    }
  };

  const renderKeyField = () => {
    if (hasStoredKey && keyMode === "keep") {
      return (
        <div className="flex items-center gap-2 text-sm">
          <span className="text-text/70">
            {t("settings.models.remoteEngine.apiKeySaved")}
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
          onChange={(e) => setNewKey(e.target.value)}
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
            <Badge variant={saved ? "success" : "secondary"}>
              {saved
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
              <Input
                id={fieldId("voice")}
                spellCheck={false}
                value={form.voice}
                onChange={update("voice")}
                disabled={busy}
              />
            </Field>
          </div>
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

          {status.kind === "success" && (
            <p className="text-sm text-green-500" role="status">
              {status.message}
            </p>
          )}
          {status.kind === "error" && (
            <p className="text-sm text-red-400 break-words" role="alert">
              {status.message}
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
            {saved && (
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
