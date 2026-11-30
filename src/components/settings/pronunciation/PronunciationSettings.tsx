import React, { useCallback, useEffect, useRef, useState } from "react";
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
import { trimTerm } from "@/lib/utils/pronunciationTerms";
import { PtBrNormalizer } from "../PtBrNormalizer";
import { ForeignTextMode } from "../ForeignTextMode";

interface Draft {
  term: string;
  replacement: string;
  caseSensitive: boolean;
}

/** Pause after the last keystroke before asking whether a term is taken. */
const DUPLICATE_CHECK_DELAY_MS = 150;

const EMPTY_DRAFT: Draft = { term: "", replacement: "", caseSensitive: false };

const sameDraft = (a: Draft, b: Draft) =>
  a.term === b.term &&
  a.replacement === b.replacement &&
  a.caseSensitive === b.caseSensitive;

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

  const trimmedTerm = trimTerm(draft.term);
  // Whether the term is taken is asked to the backend, which owns the
  // Unicode rules (graphemes, normalization, case folding): shortly after
  // the last keystroke, and only the newest answer counts. Save waits for
  // the answer about what is on screen.
  const checkKey = JSON.stringify([
    trimmedTerm,
    draft.caseSensitive,
    editingId,
    rules.map((r) => [r.id, r.term, r.case_sensitive]),
  ]);
  const [check, setCheck] = useState<{ key: string; duplicate: boolean }>();
  const checkSeq = useRef(0);
  useEffect(() => {
    const seq = ++checkSeq.current;
    if (trimmedTerm === "") return;
    const timer = setTimeout(async () => {
      let duplicate = false;
      try {
        duplicate = await commands.pronunciationTermIsDuplicate(
          rules,
          draft.term,
          draft.caseSensitive,
          editingId,
        );
      } catch (error) {
        // The save checks again and reports a duplicate.
        console.error("Failed to check the pronunciation term:", error);
      }
      if (seq === checkSeq.current) setCheck({ key: checkKey, duplicate });
    }, DUPLICATE_CHECK_DELAY_MS);
    return () => clearTimeout(timer);
    // checkKey covers every input of the check.
  }, [checkKey]);
  const checked = check?.key === checkKey;
  const duplicate = trimmedTerm !== "" && checked && check.duplicate;
  const canSave = trimmedTerm !== "" && checked && !duplicate && !saving;

  // Every mutation runs after the previous one has finished, so a save, a
  // switch and a removal never interleave or act on stale data.
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  const enqueue = <T,>(task: () => Promise<T>): Promise<T> => {
    const run = queue.current.then(task, task);
    queue.current = run.catch(() => undefined);
    return run;
  };

  // Latest form state, for code that resumes after an await.
  const latest = useRef({ draft, editingId });
  latest.current = { draft, editingId };

  const resetDraft = () => {
    setDraft(EMPTY_DRAFT);
    setEditingId(null);
  };

  const replaceRule = (rule: PronunciationRule) =>
    setRules((current) => current.map((r) => (r.id === rule.id ? rule : r)));

  const saveDraft = async () => {
    if (!canSave) return;
    const submitted = { draft, editingId };
    const input: PronunciationRuleInput = {
      term: draft.term,
      replacement: draft.replacement,
      case_sensitive: draft.caseSensitive,
    };
    setSaving(true);
    try {
      await enqueue(async () => {
        const result = submitted.editingId
          ? await commands.updatePronunciationRule(submitted.editingId, input)
          : await commands.addPronunciationRule(input);
        if (result.status !== "ok") {
          console.error("Failed to save pronunciation rule:", result.error);
          toast.error(t("settings.pronunciation.saveError"));
          return;
        }
        if (submitted.editingId) {
          replaceRule(result.data);
        } else {
          setRules((current) => [...current, result.data]);
        }
        // Clear the form only if it still holds what was submitted: the
        // user may have started another edit while this one was saving.
        const now = latest.current;
        if (
          now.editingId === submitted.editingId &&
          sameDraft(now.draft, submitted.draft)
        ) {
          resetDraft();
        }
      });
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

  // Switch value the user asked for, per rule, while it is not saved yet.
  // The switch shows it right away, so a second click before the first
  // request returns flips it back instead of repeating the first value.
  const [desiredEnabled, setDesiredEnabled] = useState<Record<string, boolean>>(
    {},
  );
  const desired = useRef<Record<string, boolean>>({});
  const forgetDesired = (id: string) => {
    delete desired.current[id];
    setDesiredEnabled({ ...desired.current });
  };

  const setEnabled = (rule: PronunciationRule, enabled: boolean) => {
    desired.current[rule.id] = enabled;
    setDesiredEnabled({ ...desired.current });
    return enqueue(async () => {
      // Send the latest wish, which may have changed while queued; a
      // later click already reconciled by an earlier task has nothing to do.
      const wanted = desired.current[rule.id];
      if (wanted === undefined) return;
      const result = await commands.setPronunciationRuleEnabled(
        rule.id,
        wanted,
      );
      if (result.status === "ok") {
        replaceRule(result.data);
        if (desired.current[rule.id] === wanted) forgetDesired(rule.id);
      } else {
        forgetDesired(rule.id);
        console.error("Failed to update pronunciation rule:", result.error);
        toast.error(t("settings.pronunciation.saveError"));
      }
    });
  };

  const removeRule = (rule: PronunciationRule) =>
    enqueue(async () => {
      const result = await commands.removePronunciationRule(rule.id);
      if (result.status === "ok") {
        if (latest.current.editingId === rule.id) resetDraft();
        setRules((current) => current.filter((r) => r.id !== rule.id));
      } else {
        console.error("Failed to remove pronunciation rule:", result.error);
        toast.error(t("settings.pronunciation.removeError"));
      }
    });

  /** Read `rule.term` with `rule` applied, on top of the other saved rules. */
  const listen = async (rule: PronunciationRule) => {
    const others = rules.filter((r) => r.id !== rule.id);
    const result = await commands.previewPronunciation(trimTerm(rule.term), [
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
      <SettingsGroup title={t("settings.pronunciation.ptBr.group")}>
        <PtBrNormalizer descriptionMode="inline" grouped={true} />
        <ForeignTextMode descriptionMode="inline" grouped={true} />
      </SettingsGroup>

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
            const enabled = desiredEnabled[rule.id] ?? rule.enabled ?? true;
            return (
              <div
                key={rule.id}
                data-testid="pronunciation-rule"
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
