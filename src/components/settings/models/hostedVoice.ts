import type { Usage } from "@/bindings";

/** Model id of the hosted voice (`hosted::MODEL_ID` in the backend). */
export const HOSTED_MODEL_ID = "fazer-ai-voice";

export type BalanceOrigin = "paid_plan" | "plan" | "community_credit";

export type SubscriptionState = "none" | "active" | "canceling" | "pastDue";

export interface BalanceView {
  usedMinutes: number;
  limitMinutes: number;
  /** The account has seconds this period, however few. */
  hasAllowance: boolean;
  remainingMinutes: number;
  /** How much of the month is used, 0 to 100. */
  percent: number;
  exhausted: boolean;
  origin: BalanceOrigin | null;
  /** Minutes of the community credit while it stands, else 0. */
  creditMinutes: number;
  resetsAt: Date | null;
  /** End of the paid period, for a subscription that ends there. */
  subscriptionEndsAt: Date | null;
  subscriptionState: SubscriptionState;
  /** Stripe Checkout can be opened (no open subscription). */
  canSubscribe: boolean;
  /** The Stripe portal can be opened (the account has a customer). */
  canManage: boolean;
}

const ORIGINS: BalanceOrigin[] = ["paid_plan", "plan", "community_credit"];

/** Stripe statuses of a subscription that is over and can be bought again. */
const ENDED = new Set(["canceled", "incomplete_expired"]);
const OWING = new Set(["past_due", "unpaid", "incomplete"]);

/** A date from the gateway, or null when it is missing or not a date. */
export const parseDate = (value: string | null | undefined): Date | null => {
  if (!value) return null;
  const parsed = new Date(value);
  return Number.isNaN(parsed.getTime()) ? null : parsed;
};

/** Whole minutes, or tenths of a minute when the allowance is under ten
 * minutes, so a small allowance never reads as "1 of 0". */
const minutes = (
  seconds: number,
  limit: number,
  round: (n: number) => number,
): number => (limit < 600 ? round(seconds / 6) / 10 : round(seconds / 60));

export function balanceView(usage: Usage): BalanceView {
  const used = Math.max(0, usage.usedSeconds ?? 0);
  const limit = Math.max(0, usage.limitSeconds ?? 0);
  const origin = ORIGINS.find((o) => o === usage.origin) ?? null;
  const credit = usage.communityCredit;
  const subscription = usage.subscription ?? null;
  const status = subscription?.status ?? "";
  const open = subscription !== null && !ENDED.has(status);
  let subscriptionState: SubscriptionState = "none";
  if (open) {
    if (OWING.has(status)) subscriptionState = "pastDue";
    else if (subscription?.cancelAtPeriodEnd) subscriptionState = "canceling";
    else subscriptionState = "active";
  }
  return {
    // A minute started counts as used, so "left" never promises a minute
    // that is not there.
    usedMinutes: minutes(used, limit, Math.ceil),
    limitMinutes: minutes(limit, limit, Math.floor),
    hasAllowance: limit > 0,
    remainingMinutes: Math.max(0, minutes(limit - used, limit, Math.floor)),
    percent: limit > 0 ? Math.min(100, (used / limit) * 100) : 100,
    exhausted: limit <= 0 || used >= limit,
    origin,
    creditMinutes:
      credit && credit.state === "active"
        ? Math.floor((credit.seconds ?? 0) / 60)
        : 0,
    resetsAt: parseDate(usage.resetsAt),
    subscriptionEndsAt: parseDate(subscription?.currentPeriodEnd),
    subscriptionState,
    canSubscribe: !open,
    canManage: subscription !== null,
  };
}

/** The code a failed read carries (`[hosted:<code>]`), if it is one. */
export function readErrorCode(message: unknown): string | null {
  if (typeof message !== "string") return null;
  const match = /\[hosted:([A-Za-z]+)\]/.exec(message);
  return match ? match[1] : null;
}

/** The code and the detail after it, of a failed read on the hosted voice. */
export function readHostedError(
  message: unknown,
): { code: string; detail: string } | null {
  const code = readErrorCode(message);
  if (code === null || typeof message !== "string") return null;
  const tag = `[hosted:${code}]`;
  const detail = message.slice(message.indexOf(tag) + tag.length).trim();
  return { code, detail };
}

const KNOWN_ERRORS = new Set([
  "offline",
  "signedOut",
  "sessionExpired",
  "quotaExceeded",
  "alreadySubscribed",
  "billingUnavailable",
  "paymentProvider",
  "noSubscription",
  "signInCancelled",
  "signInDenied",
  "signInTimedOut",
  "keychain",
  "gateway",
  "badResponse",
  "voiceUnavailable",
  "internal",
]);

export function errorKey(code: string): string {
  return `settings.models.hosted.errors.${KNOWN_ERRORS.has(code) ? code : "generic"}`;
}
