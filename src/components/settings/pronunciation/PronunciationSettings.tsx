import React, { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { CaseSensitive, Pencil, Plus, Trash2, Volume2 } from "lucide-react";
import {
  commands,
  type PronunciationRule,
  type PronunciationRuleInput,
} from "@/bindings";
import { Button } from "../../ui/Button";
import { Input } from "../../ui/Input";
import { SettingsGroup } from "../../ui/SettingsGroup";

interface Draft {
  term: string;
  replacement: string;
  caseSensitive: boolean;
}

const EMPTY_DRAFT: Draft = { term: "", replacement: "", caseSensitive: false };

/** Mirrors the duplicate check in src-tauri/src/pronunciation.rs. */
const isDuplicate = (
  rules: PronunciationRule[],
  draft: Draft,
  editingId: string | null,
): boolean => {
  const term = draft.term.trim();
  return rules.some((other) => {
    if (other.id === editingId) return false;
    const otherTerm = other.term.trim();
    if (otherTerm === term) return true;
    const eitherIgnoresCase = !other.case_sensitive || !draft.caseSensitive;
    return eitherIgnoresCase && otherTerm.toLowerCase() === term.toLowerCase();
  });
};

interface RuleSwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  label: string;
}

const RuleSwitch: React.FC<RuleSwitchProps> = ({
  checked,
  onChange,
  label,
}) => (
  <label className="inline-flex items-center cursor-pointer" title={label}>
    <input
      type="checkbox"
      className="sr-only peer"
      checked={checked}
      aria-label={label}
      onChange={(e) => onChange(e.target.checked)}
    />
    <div className="relative w-9 h-5 bg-mid-gray/20 rounded-full peer peer-focus:ring-2 peer-focus:ring-logo-primary peer-checked:after:translate-x-full rtl:peer-checked:after:-translate-x-full after:content-[''] after:absolute after:top-[2px] after:start-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-background-ui"></div>
  </label>
);

export const PronunciationSettings: React.FC = () => {
  const { t } = useTranslation();
  const [rules, setRules] = useState<PronunciationRule[]>([]);
  const [loading, setLoading] = useState(true);
  const [draft, setDraft] = useState<Draft>(EMPTY_DRAFT);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const loadRules = useCallback(async () => {
    try {
      setRules(await commands.getPronunciationRules());
    } catch (error) {
      console.error("Failed to load pronunciation rules:", error);
      toast.error(t("settings.pronunciation.loadError"));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => {
    loadRules();
  }, [loadRules]);

  const trimmedTerm = draft.term.trim();
  const duplicate = trimmedTerm !== "" && isDuplicate(rules, draft, editingId);
  const canSave = trimmedTerm !== "" && !duplicate && !saving;

  const resetDraft = () => {
    setDraft(EMPTY_DRAFT);
    setEditingId(null);
  };

  const toInput = (enabled: boolean): PronunciationRuleInput => ({
    term: draft.term,
    replacement: draft.replacement,
    case_sensitive: draft.caseSensitive,
    enabled,
  });

  const saveDraft = async () => {
    if (!canSave) return;
    setSaving(true);
    try {
      const editing = rules.find((rule) => rule.id === editingId);
      const result = editing
        ? await commands.updatePronunciationRule(
            editing.id,
            toInput(editing.enabled ?? true),
          )
        : await commands.addPronunciationRule(toInput(true));
      if (result.status === "ok") {
        resetDraft();
        await loadRules();
      } else {
        console.error("Failed to save pronunciation rule:", result.error);
        toast.error(t("settings.pronunciation.saveError"));
      }
    } finally {
      setSaving(false);
    }
  };

  const startEditing = (rule: PronunciationRule) => {
    setEditingId(rule.id);
    setDraft({
      term: rule.term,
      replacement: rule.replacement,
      caseSensitive: rule.case_sensitive ?? false,
    });
  };

  const setEnabled = async (rule: PronunciationRule, enabled: boolean) => {
    const result = await commands.updatePronunciationRule(rule.id, {
      term: rule.term,
      replacement: rule.replacement,
      case_sensitive: rule.case_sensitive ?? false,
      enabled,
    });
    if (result.status === "ok") {
      setRules((current) =>
        current.map((r) => (r.id === rule.id ? result.data : r)),
      );
    } else {
      console.error("Failed to update pronunciation rule:", result.error);
      toast.error(t("settings.pronunciation.saveError"));
    }
  };

  const removeRule = async (rule: PronunciationRule) => {
    const result = await commands.removePronunciationRule(rule.id);
    if (result.status === "ok") {
      if (editingId === rule.id) resetDraft();
      setRules((current) => current.filter((r) => r.id !== rule.id));
    } else {
      console.error("Failed to remove pronunciation rule:", result.error);
      toast.error(t("settings.pronunciation.removeError"));
    }
  };

  /** Read `rule.term` with `rule` applied, on top of the other saved rules. */
  const listen = async (rule: PronunciationRule) => {
    const others = rules.filter((r) => r.id !== rule.id);
    const result = await commands.previewPronunciation(rule.term.trim(), [
      { ...rule, enabled: true },
      ...others,
    ]);
    if (result.status !== "ok") {
      console.error("Failed to preview pronunciation:", result.error);
      toast.error(t("settings.pronunciation.listenError"));
    }
  };

  const listenToDraft = () =>
    listen({
      id: editingId ?? "draft",
      term: draft.term,
      replacement: draft.replacement,
      case_sensitive: draft.caseSensitive,
      enabled: true,
    });

  return (
    <div className="max-w-3xl w-full mx-auto space-y-6">
      <SettingsGroup
        title={t("settings.pronunciation.title")}
        description={t("settings.pronunciation.description")}
      >
        <form
          className="px-4 py-3 space-y-2"
          onSubmit={(e) => {
            e.preventDefault();
            saveDraft();
          }}
        >
          <div className="flex flex-wrap gap-2 items-end">
            <label className="flex flex-col gap-1 flex-1 min-w-36">
              <span className="text-xs text-mid-gray">
                {t("settings.pronunciation.term")}
              </span>
              <Input
                variant="compact"
                value={draft.term}
                placeholder={t("settings.pronunciation.termPlaceholder")}
                onChange={(e) => setDraft({ ...draft, term: e.target.value })}
              />
            </label>
            <label className="flex flex-col gap-1 flex-1 min-w-36">
              <span className="text-xs text-mid-gray">
                {t("settings.pronunciation.replacement")}
              </span>
              <Input
                variant="compact"
                value={draft.replacement}
                placeholder={t("settings.pronunciation.replacementPlaceholder")}
                onChange={(e) =>
                  setDraft({ ...draft, replacement: e.target.value })
                }
              />
            </label>
          </div>
          <div className="flex flex-wrap gap-2 items-center justify-between">
            <label className="inline-flex items-center gap-2 text-sm cursor-pointer">
              <input
                type="checkbox"
                className="accent-logo-primary"
                checked={draft.caseSensitive}
                onChange={(e) =>
                  setDraft({ ...draft, caseSensitive: e.target.checked })
                }
              />
              {t("settings.pronunciation.caseSensitive")}
            </label>
            <div className="flex gap-2">
              <Button
                type="button"
                variant="secondary"
                size="sm"
                className="flex items-center gap-1"
                disabled={trimmedTerm === ""}
                onClick={listenToDraft}
              >
                <Volume2 className="w-4 h-4" />
                {t("settings.pronunciation.listen")}
              </Button>
              {editingId && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={resetDraft}
                >
                  {t("settings.pronunciation.cancel")}
                </Button>
              )}
              <Button
                type="submit"
                variant="primary"
                size="sm"
                className="flex items-center gap-1"
                disabled={!canSave}
              >
                {!editingId && <Plus className="w-4 h-4" />}
                {editingId
                  ? t("settings.pronunciation.save")
                  : t("settings.pronunciation.add")}
              </Button>
            </div>
          </div>
          {duplicate && (
            <p className="text-xs text-red-400">
              {t("settings.pronunciation.duplicate")}
            </p>
          )}
        </form>

        {loading ? null : rules.length === 0 ? (
          <div className="px-4 py-3 text-sm text-center text-text/60">
            {t("settings.pronunciation.empty")}
          </div>
        ) : (
          rules.map((rule) => {
            const enabled = rule.enabled ?? true;
            return (
              <div
                key={rule.id}
                className={`px-4 py-2 flex items-center gap-3 ${
                  editingId === rule.id ? "bg-logo-primary/10" : ""
                }`}
              >
                <RuleSwitch
                  checked={enabled}
                  onChange={(checked) => setEnabled(rule, checked)}
                  label={t("settings.pronunciation.toggle")}
                />
                <div
                  className={`flex-1 min-w-0 text-sm ${
                    enabled ? "" : "opacity-50"
                  }`}
                >
                  <span className="font-semibold break-words">{rule.term}</span>
                  <span className="text-mid-gray mx-2">→</span>
                  <span className="break-words">{rule.replacement}</span>
                  {rule.case_sensitive && (
                    <span
                      className="ms-2 inline-flex align-middle text-mid-gray"
                      title={t("settings.pronunciation.caseSensitive")}
                      aria-label={t("settings.pronunciation.caseSensitive")}
                    >
                      <CaseSensitive className="w-4 h-4" />
                    </span>
                  )}
                </div>
                <div className="flex gap-1 shrink-0">
                  <Button
                    variant="ghost"
                    size="sm"
                    title={t("settings.pronunciation.listen")}
                    aria-label={t("settings.pronunciation.listen")}
                    onClick={() => listen(rule)}
                  >
                    <Volume2 className="w-4 h-4" />
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    title={t("settings.pronunciation.edit")}
                    aria-label={t("settings.pronunciation.edit")}
                    onClick={() => startEditing(rule)}
                  >
                    <Pencil className="w-4 h-4" />
                  </Button>
                  <Button
                    variant="danger-ghost"
                    size="sm"
                    title={t("settings.pronunciation.remove")}
                    aria-label={t("settings.pronunciation.remove")}
                    onClick={() => removeRule(rule)}
                  >
                    <Trash2 className="w-4 h-4" />
                  </Button>
                </div>
              </div>
            );
          })
        )}
      </SettingsGroup>
    </div>
  );
};
