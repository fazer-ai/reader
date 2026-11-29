import { describe, expect, test } from "bun:test";
import type { Usage } from "../../src/bindings";
import {
  balanceView,
  errorKey,
  HOSTED_MODEL_ID,
  readErrorCode,
  readHostedError,
} from "../../src/components/settings/models/hostedVoice";

const usage = (changes: Partial<Usage>): Usage => ({
  plan: null,
  usedSeconds: 0,
  limitSeconds: 0,
  planSeconds: 0,
  origin: null,
  communityCredit: null,
  subscription: null,
  periodStart: "2026-11-01T00:00:00.000Z",
  resetsAt: "2026-12-01T00:00:00.000Z",
  ...changes,
});

describe("balance", () => {
  test("minutes used, left and the limit's origin", () => {
    const view = balanceView(
      usage({
        usedSeconds: 750,
        limitSeconds: 3600,
        planSeconds: 3600,
        origin: "paid_plan",
        subscription: {
          status: "active",
          currentPeriodEnd: "2026-12-29T00:00:00.000Z",
          cancelAtPeriodEnd: false,
        },
      }),
    );
    expect(view.usedMinutes).toBe(13);
    expect(view.limitMinutes).toBe(60);
    expect(view.remainingMinutes).toBe(47);
    expect(view.origin).toBe("paid_plan");
    expect(view.exhausted).toBe(false);
    expect(view.percent).toBeCloseTo(20.8, 1);
    expect(view.resetsAt?.toISOString()).toBe("2026-12-01T00:00:00.000Z");
    expect(view.canSubscribe).toBe(false);
    expect(view.canManage).toBe(true);
    expect(view.subscriptionState).toBe("active");
  });

  test("the community credit, with no plan", () => {
    const view = balanceView(
      usage({
        usedSeconds: 0,
        limitSeconds: 1800,
        origin: "community_credit",
        communityCredit: { seconds: 1800, usedSeconds: 0, state: "active" },
      }),
    );
    expect(view.origin).toBe("community_credit");
    expect(view.creditMinutes).toBe(30);
    expect(view.canSubscribe).toBe(true);
    expect(view.canManage).toBe(false);
  });

  test("a revoked credit is not shown as credit", () => {
    const view = balanceView(
      usage({
        communityCredit: { seconds: 1800, usedSeconds: 600, state: "revoked" },
      }),
    );
    expect(view.creditMinutes).toBe(0);
  });

  test("out of minutes, and with no plan at all", () => {
    expect(
      balanceView(usage({ usedSeconds: 3650, limitSeconds: 3600 })).exhausted,
    ).toBe(true);
    expect(
      balanceView(usage({ usedSeconds: 3650, limitSeconds: 3600 }))
        .remainingMinutes,
    ).toBe(0);
    const none = balanceView(usage({}));
    expect(none.exhausted).toBe(true);
    expect(none.origin).toBe(null);
    expect(none.percent).toBe(100);
  });

  test("an older gateway without the new fields", () => {
    const view = balanceView({ usedSeconds: 60, limitSeconds: 600 });
    expect(view.origin).toBe(null);
    expect(view.resetsAt).toBe(null);
    expect(view.canSubscribe).toBe(true);
    expect(view.remainingMinutes).toBe(9);
  });

  test("an allowance under a minute still counts", () => {
    const view = balanceView(usage({ limitSeconds: 30, usedSeconds: 10 }));
    expect(view.hasAllowance).toBe(true);
    expect(view.limitMinutes).toBe(0.5);
    expect(view.usedMinutes).toBe(0.2);
    expect(view.remainingMinutes).toBe(0.3);
    expect(view.exhausted).toBe(false);
  });

  test("a malformed date is no date", () => {
    const view = balanceView(
      usage({
        resetsAt: "not a date",
        subscription: {
          status: "active",
          currentPeriodEnd: "garbage",
          cancelAtPeriodEnd: true,
        },
      }),
    );
    expect(view.resetsAt).toBe(null);
    expect(view.subscriptionEndsAt).toBe(null);
    expect(view.subscriptionState).toBe("canceling");
  });

  test("subscription states", () => {
    const sub = (status: string, cancelAtPeriodEnd = false) =>
      balanceView(
        usage({
          subscription: { status, currentPeriodEnd: null, cancelAtPeriodEnd },
        }),
      );
    expect(sub("active", true).subscriptionState).toBe("canceling");
    expect(sub("past_due").subscriptionState).toBe("pastDue");
    expect(sub("unpaid").subscriptionState).toBe("pastDue");
    expect(sub("past_due").canSubscribe).toBe(false);
    // An ended subscription can be bought again, and its portal still opens.
    expect(sub("canceled").canSubscribe).toBe(true);
    expect(sub("canceled").canManage).toBe(true);
    expect(sub("canceled").subscriptionState).toBe("none");
  });
});

describe("errors", () => {
  test("finds the tag a read carries", () => {
    expect(
      readErrorCode(
        "TTS synthesis failed: [hosted:quotaExceeded] quotaExceeded",
      ),
    ).toBe("quotaExceeded");
    expect(readErrorCode("[hosted:offline] offline")).toBe("offline");
    expect(readErrorCode("speech endpoint returned 500")).toBe(null);
    expect(readErrorCode(undefined)).toBe(null);
  });

  test("keeps the detail after the tag", () => {
    expect(
      readHostedError(
        "TTS synthesis failed: [hosted:keychain] system keychain error: locked",
      ),
    ).toEqual({ code: "keychain", detail: "system keychain error: locked" });
    expect(readHostedError("other")).toBe(null);
  });

  test("unknown codes fall back to a generic message", () => {
    expect(errorKey("sessionExpired")).toBe(
      "settings.models.hosted.errors.sessionExpired",
    );
    expect(errorKey("somethingNew")).toBe(
      "settings.models.hosted.errors.generic",
    );
  });

  test("the model id matches the backend", () => {
    expect(HOSTED_MODEL_ID).toBe("fazer-ai-voice");
  });
});
