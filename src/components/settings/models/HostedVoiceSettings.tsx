import React, { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ask } from "@tauri-apps/plugin-dialog";
import { listen } from "@tauri-apps/api/event";
import { Loader2, Sparkles } from "lucide-react";
import {
  commands,
  type AccountStatus,
  type UiError,
  type Usage,
  type Voice,
} from "@/bindings";
import { useModelStore } from "@/stores/modelStore";
import Badge from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { Dropdown } from "../../ui/Dropdown";
import { balanceView, errorKey, HOSTED_MODEL_ID } from "./hostedVoice";

const HV = "settings.models.hosted";

/** Seconds after coming back from Stripe at which the balance is read again. */
const RETURN_RELOADS_MS = [0, 3000, 10000, 30000];

type Failure = { code: string; params: Record<string, string> };

const failure = (error: unknown): Failure => {
  if (
    typeof error === "object" &&
    error !== null &&
    typeof (error as UiError).code === "string"
  ) {
    const params = Object.fromEntries(
      Object.entries((error as UiError).params ?? {}).filter(
        (entry): entry is [string, string] => entry[1] !== undefined,
      ),
    );
    return { code: (error as UiError).code, params };
  }
  return { code: "internal", params: { detail: String(error) } };
};

type Busy = "signIn" | "signOut" | "checkout" | "portal" | null;

export const HostedVoiceSettings: React.FC = () => {
  const { t, i18n } = useTranslation();
  const currentModel = useModelStore((s) => s.currentModel);
  const selectModel = useModelStore((s) => s.selectModel);
  const loadModels = useModelStore((s) => s.loadModels);
  const loadCurrentModel = useModelStore((s) => s.loadCurrentModel);
  const [account, setAccount] = useState<AccountStatus | null>(null);
  const [usage, setUsage] = useState<Usage | null>(null);
  const [voices, setVoices] = useState<Voice[]>([]);
  const [error, setError] = useState<Failure | null>(null);
  const [usageError, setUsageError] = useState<Failure | null>(null);
  const [voicesError, setVoicesError] = useState<Failure | null>(null);
  const [busy, setBusy] = useState<Busy>(null);
  // Checkout or the portal was opened: the balance is read again when the
  // window gets the focus back.
  const awaitingReturn = useRef(false);
  const reloadTimers = useRef<ReturnType<typeof setTimeout>[]>([]);
  // Bumped on every session change (sign-in, sign-out, an event from the
  // backend) and on unmount: an answer started before it is dropped.
  const generation = useRef(0);
  const mounted = useRef(true);
  const voicesGeneration = useRef(-1);
  const signInAttempt = useRef(0);
  const returnedWhileOpening = useRef(false);
  const voicesSeq = useRef(0);
  const accountState = useRef<AccountStatus["state"] | null>(null);
  const opening = useRef(false);
  const voiceSeq = useRef(0);
  const usageSeq = useRef(0);

  const signedIn = account?.state === "signed_in";
  accountState.current = account?.state ?? null;

  const loadUsage = useCallback(async () => {
    const asked = generation.current;
    // Only the newest read of the balance is applied: polls and a manual
    // refresh can overlap.
    const seq = ++usageSeq.current;
    const current = () =>
      asked === generation.current && seq === usageSeq.current;
    try {
      const result = await commands.getHostedUsage();
      if (!current()) return;
      // The balance has its own error: a poll never clears the error of
      // an action (Checkout, the portal, a voice change).
      if (result.status === "ok") {
        setUsage(result.data);
        setUsageError(null);
      } else {
        setUsageError(failure(result.error));
      }
    } catch (err) {
      if (current()) setUsageError(failure(err));
    }
  }, []);

  const newSession = useCallback(() => {
    generation.current += 1;
    awaitingReturn.current = false;
    reloadTimers.current.forEach(clearTimeout);
    reloadTimers.current = [];
    setUsage(null);
    setUsageError(null);
    setVoicesError(null);
    // The catalog belongs to a session too: a new one loads its own.
    voicesSeq.current += 1;
    voicesGeneration.current = -1;
    setVoices([]);
  }, []);

  const loadVoices = useCallback(async () => {
    // Only the newest catalog is applied.
    const seq = ++voicesSeq.current;
    const asked = generation.current;
    const current = () => seq === voicesSeq.current;
    try {
      const result = await commands.getHostedVoices();
      if (!current()) return;
      if (result.status === "ok") {
        setVoices(result.data);
        setVoicesError(null);
        voicesGeneration.current = asked;
      } else {
        setVoicesError(failure(result.error));
      }
    } catch (err) {
      if (current()) setVoicesError(failure(err));
    }
  }, []);

  const loadAccount = useCallback(async () => {
    const asked = generation.current;
    try {
      const voiceAsked = voiceSeq.current;
      const result = await commands.getHostedAccount();
      // A session change while it was asked: the newer read wins.
      if (asked !== generation.current) return null;
      if (result.status === "ok") {
        // A voice chosen while it was asked is kept on screen.
        setAccount((prev) =>
          voiceAsked !== voiceSeq.current && prev
            ? { ...result.data, voice: prev.voice }
            : result.data,
        );
        return result.data;
      }
      setError(failure(result.error));
    } catch (err) {
      if (asked === generation.current) setError(failure(err));
    }
    return null;
  }, []);

  const refreshAll = useCallback(async () => {
    const asked = generation.current;
    const status = await loadAccount();
    // A session change meanwhile: its own refresh decides.
    if (asked !== generation.current) return;
    if (status?.state === "signed_in") {
      await Promise.all([loadUsage(), loadVoices()]);
    } else {
      setUsage(null);
    }
  }, [loadAccount, loadUsage, loadVoices]);

  useEffect(() => {
    mounted.current = true;
    void refreshAll();
    const unlisten = listen("hosted-account-changed", () => {
      // A voice change keeps the session, its balance and a pending return
      // from Stripe. Only a change of state (signed out, expired, signed
      // in) starts over.
      void (async () => {
        const before = accountState.current;
        const result = await commands.getHostedAccount().catch(() => null);
        if (result?.status === "ok" && result.data.state !== before) {
          newSession();
        }
        void refreshAll();
        void loadModels();
      })();
    });
    return () => {
      mounted.current = false;
      generation.current += 1;
      void unlisten.then((stop) => stop());
    };
  }, [refreshAll, loadModels, newSession]);

  // Back from Checkout or the portal: ask the gateway to read Stripe again,
  // then the balance a few times, as the webhook can be late.
  const onReturn = useCallback(() => {
    if (!awaitingReturn.current) return;
    awaitingReturn.current = false;
    reloadTimers.current.forEach(clearTimeout);
    const asked = generation.current;
    void commands
      .refreshHostedBilling()
      .catch(() => undefined)
      .finally(() => {
        if (!mounted.current || asked !== generation.current) return;
        reloadTimers.current = RETURN_RELOADS_MS.map((ms) =>
          setTimeout(() => void loadUsage(), ms),
        );
      });
  }, [loadUsage]);

  useEffect(() => {
    const onFocus = () => {
      // Back while the page was still being opened: replayed once the
      // opener answers.
      if (opening.current) {
        if (awaitingReturn.current) returnedWhileOpening.current = true;
        return;
      }
      onReturn();
    };
    window.addEventListener("focus", onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
      reloadTimers.current.forEach(clearTimeout);
    };
  }, [onReturn]);

  const handleSignIn = async () => {
    const attempt = ++signInAttempt.current;
    // A cancelled attempt's late answer changes nothing.
    const current = () => attempt === signInAttempt.current;
    setBusy("signIn");
    setError(null);
    newSession();
    setAccount((prev) => (prev ? { ...prev, signing_in: true } : prev));
    try {
      const result = await commands.signInHosted({
        title: t(`${HV}.callback.title`),
        message: t(`${HV}.callback.message`),
        failed_title: t(`${HV}.callback.failedTitle`),
        failed_message: t(`${HV}.callback.failedMessage`),
      });
      if (!current()) return;
      if (result.status === "ok") {
        setAccount(result.data);
        await Promise.all([
          loadUsage(),
          loadVoices(),
          loadModels(),
          loadCurrentModel(),
        ]);
      } else {
        setError(failure(result.error));
        await loadAccount();
      }
    } catch (err) {
      if (current()) {
        setError(failure(err));
        setAccount((prev) => (prev ? { ...prev, signing_in: false } : prev));
        await loadAccount();
      }
    } finally {
      if (current()) setBusy(null);
    }
  };

  const handleCancel = async () => {
    // The screen is free at once, even if the backend is still finishing
    // an exchange it will now discard.
    signInAttempt.current += 1;
    setBusy(null);
    setAccount((prev) => (prev ? { ...prev, signing_in: false } : prev));
    await commands.cancelHostedSignIn().catch(() => undefined);
    await loadAccount();
  };

  const handleSignOut = async () => {
    const confirmed = await ask(t(`${HV}.signOutConfirm`), {
      title: t(`${HV}.signOutTitle`),
      kind: "warning",
    });
    if (!confirmed) return;
    setBusy("signOut");
    newSession();
    try {
      const result = await commands.signOutHosted();
      if (result.status === "error") setError(failure(result.error));
      else setError(null);
    } catch (err) {
      setError(failure(err));
    } finally {
      newSession();
      // Also when the sign-out failed: a session still there gets its
      // balance back.
      await Promise.all([refreshAll(), loadModels(), loadCurrentModel()]);
      setBusy(null);
    }
  };

  const openStripe = async (which: "checkout" | "portal") => {
    setBusy(which);
    setError(null);
    // Armed before the browser opens: the window may lose and regain the
    // focus before the command answers.
    awaitingReturn.current = true;
    opening.current = true;
    returnedWhileOpening.current = false;
    try {
      const result =
        which === "checkout"
          ? await commands.openHostedCheckout()
          : await commands.openHostedPortal();
      if (result.status !== "ok") {
        awaitingReturn.current = false;
        setError(failure(result.error));
      }
    } catch (err) {
      awaitingReturn.current = false;
      setError(failure(err));
    } finally {
      opening.current = false;
      if (returnedWhileOpening.current) {
        returnedWhileOpening.current = false;
        onReturn();
      }
      setBusy(null);
    }
  };

  const handleVoice = useCallback(async (voice: string) => {
    const asked = generation.current;
    const seq = ++voiceSeq.current;
    const current = () =>
      asked === generation.current && seq === voiceSeq.current;
    try {
      const result = await commands.setHostedVoice(voice);
      if (!current()) return;
      // Only the voice: the rest of the account comes from its own reads.
      if (result.status === "ok") {
        setAccount((prev) =>
          prev ? { ...prev, voice: result.data.voice } : prev,
        );
        // A read that started before this write was saved must not undo it.
        voiceSeq.current += 1;
      } else setError(failure(result.error));
    } catch (err) {
      if (current()) setError(failure(err));
    }
  }, []);

  // A saved voice the gateway no longer offers is replaced by the first one,
  // the voice the dropdown shows, so reads and the screen agree.
  useEffect(() => {
    if (account?.state !== "signed_in" || voices.length === 0) return;
    // Only against this session's own catalog.
    if (voicesGeneration.current !== generation.current) return;
    const missing = account.voice;
    if (missing && !voices.some((v) => v.id === missing)) {
      const seq = voicesSeq.current;
      const asked = generation.current;
      const voiceAsked = voiceSeq.current;
      // Compare-and-set in the backend: a voice saved meanwhile is kept.
      void commands
        .replaceDroppedHostedVoice(missing, voices[0].id)
        .then((result) => {
          if (
            result.status === "ok" &&
            seq === voicesSeq.current &&
            asked === generation.current &&
            voiceAsked === voiceSeq.current
          )
            setAccount((prev) =>
              prev ? { ...prev, voice: result.data.voice } : prev,
            );
        })
        .catch(() => undefined);
    }
  }, [account?.state, account?.voice, voices]);

  const formatDate = (date: Date | null) =>
    date
      ? new Intl.DateTimeFormat(i18n.language, { dateStyle: "long" }).format(
          date,
        )
      : "";

  const balance = usage ? balanceView(usage) : null;
  const inUse = currentModel === HOSTED_MODEL_ID;
  const signingIn = busy === "signIn" || account?.signing_in === true;
  // A chosen voice the gateway no longer offers shows as its first one, the
  // voice reads use then.
  const selectedVoice =
    voices.find((v) => v.id === account?.voice)?.id ?? voices[0]?.id ?? null;

  const renderBalance = () => {
    if (!balance) {
      return usageError ? null : (
        <p className="text-sm text-text/50">{t(`${HV}.balance.loading`)}</p>
      );
    }
    const date = formatDate(balance.resetsAt);
    return (
      <div className="flex flex-col gap-2" data-testid="hosted-balance">
        <div className="flex items-baseline justify-between gap-2">
          <span className="text-sm font-medium">
            {t(`${HV}.balance.title`)}
          </span>
          {balance.hasAllowance && (
            <span className="text-sm text-text/70">
              {t(`${HV}.balance.remaining`, {
                count: balance.remainingMinutes,
              })}
            </span>
          )}
        </div>
        {balance.hasAllowance && (
          <>
            <div
              className="h-2 bg-mid-gray/20 rounded-full overflow-hidden"
              role="progressbar"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={Math.round(balance.percent)}
            >
              <div
                className={`h-full rounded-full ${balance.exhausted ? "bg-red-400" : "bg-logo-primary"}`}
                style={{ width: `${balance.percent}%` }}
              />
            </div>
            <p className="text-sm text-text/70">
              {t(`${HV}.balance.used`, {
                used: balance.usedMinutes,
                limit: balance.limitMinutes,
              })}
            </p>
          </>
        )}
        {balance.origin && (
          <p className="text-sm text-text/70">
            {t(`${HV}.origin.${balance.origin}`)}
          </p>
        )}
        {!balance.hasAllowance ? (
          <p className="text-sm text-yellow-500" role="status">
            {t(`${HV}.balance.none`)}
          </p>
        ) : balance.exhausted ? (
          <p className="text-sm text-yellow-500" role="status">
            {date
              ? t(`${HV}.balance.exhausted`, { date })
              : t(`${HV}.balance.exhaustedNoDate`)}
          </p>
        ) : (
          date && (
            <p className="text-xs text-text/50">
              {t(`${HV}.balance.resets`, { date })}
            </p>
          )
        )}
        {balance.subscriptionState === "canceling" && (
          <p className="text-sm text-text/70">
            {balance.subscriptionEndsAt
              ? t(`${HV}.subscription.canceling`, {
                  date: formatDate(balance.subscriptionEndsAt),
                })
              : t(`${HV}.subscription.cancelingNoDate`)}
          </p>
        )}
        {balance.subscriptionState === "pastDue" && (
          <p className="text-sm text-yellow-500" role="status">
            {t(`${HV}.subscription.pastDue`)}
          </p>
        )}
        <div className="flex flex-wrap items-center gap-2 pt-1">
          {balance.canSubscribe && (
            <Button
              variant="primary"
              onClick={() => void openStripe("checkout")}
              disabled={busy !== null}
            >
              {busy === "checkout" ? (
                <Loader2 className="w-4 h-4 animate-spin" />
              ) : (
                t(`${HV}.subscribe`)
              )}
            </Button>
          )}
          {balance.canManage && (
            <Button
              variant="secondary"
              onClick={() => void openStripe("portal")}
              disabled={busy !== null}
            >
              {busy === "portal" ? (
                <Loader2 className="w-4 h-4 animate-spin" />
              ) : (
                t(`${HV}.manage`)
              )}
            </Button>
          )}
          <span className="text-xs text-text/50">{t(`${HV}.browserHint`)}</span>
        </div>
      </div>
    );
  };

  return (
    <div
      className="flex flex-col gap-3 rounded-xl px-4 py-3 border-2 border-mid-gray/20"
      data-testid="hosted-voice"
    >
      <div className="flex items-start justify-between gap-3">
        <div className="flex flex-col gap-1 min-w-0">
          <div className="flex items-center gap-2 flex-wrap">
            <Sparkles className="w-4 h-4 text-logo-primary shrink-0" />
            <h3 className="text-base font-semibold">{t(`${HV}.section`)}</h3>
            {signedIn && inUse && (
              <Badge variant="primary">{t(`${HV}.inUse`)}</Badge>
            )}
          </div>
          <p className="text-sm text-text/60">{t(`${HV}.description`)}</p>
        </div>
        {signedIn && !inUse && (
          <Button
            variant="primary-soft"
            size="sm"
            className="shrink-0"
            onClick={() => void selectModel(HOSTED_MODEL_ID)}
            disabled={busy !== null}
          >
            {t(`${HV}.use`)}
          </Button>
        )}
      </div>

      {account?.custom_origin && (
        <p className="text-xs text-yellow-500 font-mono break-all">
          {t(`${HV}.devOrigin`, { origin: account.origin })}
        </p>
      )}

      {account && account.state !== "signed_in" && (
        <div className="flex flex-col gap-2">
          {account.state === "expired" && (
            <p className="text-sm text-yellow-500" role="status">
              {t(`${HV}.expired`)}
            </p>
          )}
          {signingIn ? (
            <div className="flex items-center gap-2">
              <Loader2 className="w-4 h-4 animate-spin text-logo-primary" />
              <p className="text-sm text-text/70">{t(`${HV}.waiting`)}</p>
              <Button
                variant="ghost"
                size="sm"
                className="ml-auto"
                onClick={() => void handleCancel()}
              >
                {t(`${HV}.cancel`)}
              </Button>
            </div>
          ) : (
            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="primary"
                onClick={() => void handleSignIn()}
                disabled={busy !== null}
              >
                {account.state === "expired"
                  ? t(`${HV}.signInAgain`)
                  : t(`${HV}.signIn`)}
              </Button>
              <span className="text-xs text-text/50">
                {t(`${HV}.signInHint`)}
              </span>
            </div>
          )}
        </div>
      )}

      {signedIn && (
        <div className="flex flex-col gap-3">
          <p className="text-sm text-green-500">{t(`${HV}.signedIn`)}</p>
          {renderBalance()}
          <div className="flex flex-col gap-1">
            <span className="text-sm font-medium">{t(`${HV}.voice`)}</span>
            {voices.length > 0 && (
              <Dropdown
                className="w-64"
                options={voices.map((v) => ({
                  value: v.id,
                  label: v.name || v.id,
                }))}
                selectedValue={selectedVoice}
                onSelect={(value) => void handleVoice(value)}
                disabled={busy !== null}
              />
            )}
            {voicesError
              ? // Also next to a list already loaded, and said once when it
                // is the balance's own failure.
                voicesError.code !== usageError?.code && (
                  <p className="text-sm text-red-400 break-words" role="alert">
                    {t(errorKey(voicesError.code), voicesError.params)}
                  </p>
                )
              : voices.length === 0 &&
                // "No voices" only once the catalog answered empty.
                voicesGeneration.current === generation.current && (
                  <p className="text-sm text-text/50">{t(`${HV}.noVoices`)}</p>
                )}
          </div>
        </div>
      )}

      {signedIn && usageError && (
        <p className="text-sm text-red-400 break-words" role="alert">
          {t(errorKey(usageError.code), usageError.params)}
        </p>
      )}
      {error && error.code !== "signInCancelled" && (
        <p className="text-sm text-red-400 break-words" role="alert">
          {t(errorKey(error.code), error.params)}
        </p>
      )}

      {(signedIn || account?.state === "expired") && (
        <div className="flex items-center gap-2">
          {signedIn && (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => void refreshAll()}
              disabled={busy !== null}
            >
              {t(`${HV}.refresh`)}
            </Button>
          )}
          <Button
            variant="danger-ghost"
            size="sm"
            className="ml-auto"
            onClick={() => void handleSignOut()}
            disabled={busy !== null}
          >
            {busy === "signOut" ? (
              <Loader2 className="w-4 h-4 animate-spin" />
            ) : (
              t(`${HV}.signOut`)
            )}
          </Button>
        </div>
      )}
    </div>
  );
};
