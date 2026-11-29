import { test, expect, type Page } from "@playwright/test";
import { mockTauri, invokeCalls } from "./tauri-mock";

const kokoro = {
  id: "kokoro",
  name: "Kokoro-82M",
  description: "Fast and accurate",
  filename: "kokoro",
  url: null,
  size_mb: 115,
  is_downloaded: true,
  is_downloading: false,
  partial_size: 0,
  is_directory: true,
  engine_type: "Kokoro",
  accuracy_score: 0.8,
  speed_score: 0.85,
  is_recommended: true,
  supported_languages: ["en"],
  is_custom: false,
  components: [],
};

const hostedModel = {
  ...kokoro,
  id: "fazer-ai-voice",
  name: "fazer.ai voice",
  description: "Hosted voice of your fazer.ai account",
  filename: "fazer-ai-voice",
  size_mb: 0,
  engine_type: "FazerAiHosted",
  accuracy_score: 0,
  speed_score: 0,
  is_recommended: false,
};

const account = (state: string, extra: Record<string, unknown> = {}) => ({
  state,
  origin: "https://reader.fazer.ai",
  custom_origin: false,
  voice: null,
  signing_in: false,
  ...extra,
});

const usage = (extra: Record<string, unknown> = {}) => ({
  plan: { id: "1", name: "Mensal" },
  usedSeconds: 750,
  limitSeconds: 3600,
  planSeconds: 3600,
  origin: "paid_plan",
  communityCredit: null,
  subscription: {
    status: "active",
    currentPeriodEnd: "2026-12-29T00:00:00.000Z",
    cancelAtPeriodEnd: false,
  },
  periodStart: "2026-11-29T00:00:00.000Z",
  resetsAt: "2026-12-29T00:00:00.000Z",
  ...extra,
});

const voices = [
  { id: "ryan", name: "Ryan", language: "pt-BR" },
  { id: "ana", name: "Ana", language: "pt-BR" },
];

async function openModels(page: Page) {
  await page.goto("/");
  await page.getByText("Models", { exact: true }).first().click();
  await expect(page.getByText("fazer.ai voice").first()).toBeVisible();
}

/** Lets the test emit backend events. Layered over mockTauri. */
async function mockEvents(page: Page) {
  await page.addInitScript(() => {
    const w = window as any;
    const internals = w.__TAURI_INTERNALS__;
    const callbacks = new Map<number, (message: unknown) => void>();
    const listeners: { event: string; handler: number }[] = [];
    const transform = internals.transformCallback;
    internals.transformCallback = (cb: (message: unknown) => void) => {
      const id = transform(cb);
      callbacks.set(id, cb);
      return id;
    };
    w.__emit = (event: string, payload: unknown) => {
      for (const l of listeners.filter((l) => l.event === event))
        callbacks.get(l.handler)?.({ event, id: l.handler, payload });
    };
    w.__listening = (event: string) => listeners.some((l) => l.event === event);
    const invoke = internals.invoke;
    internals.invoke = async (cmd: string, args: any) => {
      if (cmd === "plugin:event|listen")
        listeners.push({ event: args.event, handler: args.handler });
      return invoke(cmd, args);
    };
  });
}

const section = (page: Page) => page.getByTestId("hosted-voice");

test.describe("fazer.ai voice", () => {
  // A release build until the gateway is live: no section, nothing asked
  // of the account.
  test("a build that does not offer it shows no fazer.ai voice", async ({
    page,
  }) => {
    await mockTauri(page, {
      hosted_voice_offered: false,
      get_available_models: [kokoro],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_hosted_account: account("signed_out"),
    });
    await page.goto("/");
    await page.getByText("Models", { exact: true }).first().click();
    await expect(page.getByText("Kokoro-82M").first()).toBeVisible();
    await expect(section(page)).toHaveCount(0);
    await expect(
      page.getByRole("heading", { name: "fazer.ai voice" }),
    ).toHaveCount(0);
    const calls = await invokeCalls(page);
    expect(calls.map((c) => c.cmd)).toContain("hosted_voice_offered");
    expect(calls.some((c) => c.cmd.includes("hosted_account"))).toBe(false);
  });

  test("signed out, it offers to sign in through the browser", async ({
    page,
  }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_hosted_account: account("signed_out"),
      sign_in_hosted: account("signed_in"),
      get_hosted_usage: usage(),
      get_hosted_voices: voices,
    });
    await openModels(page);
    await expect(
      section(page).getByText("No password is typed here."),
    ).toBeVisible();
    await section(page)
      .getByRole("button", { name: "Sign in with your fazer.ai account" })
      .click();
    await expect(
      section(page).getByText("13 of 60 minutes used"),
    ).toBeVisible();
    const calls = await invokeCalls(page);
    const signIn = calls.find((c) => c.cmd === "sign_in_hosted");
    expect(signIn?.args).toEqual({
      page: {
        title: "All set",
        message:
          "Your fazer.ai account is connected. You can go back to fazer.ai reader.",
        failed_title: "Could not connect",
        failed_message:
          "Your fazer.ai account was not connected. Go back to fazer.ai reader to try again.",
      },
    });
  });

  test("signed in, it shows the minutes, where they come from and when they renew", async ({
    page,
  }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_hosted_account: account("signed_in"),
      get_hosted_usage: usage(),
      get_hosted_voices: voices,
    });
    await openModels(page);
    const s = section(page);
    await expect(
      s.getByText("Connected to your fazer.ai account"),
    ).toBeVisible();
    await expect(s.getByText("13 of 60 minutes used")).toBeVisible();
    await expect(s.getByText("47 min left")).toBeVisible();
    await expect(
      s.getByText("Your minutes come from your paid plan."),
    ).toBeVisible();
    await expect(s.getByText(/Renews on/)).toBeVisible();
    await expect(
      s.getByRole("button", { name: "Manage subscription" }),
    ).toBeVisible();
    await expect(s.getByRole("button", { name: "Subscribe" })).toHaveCount(0);

    await s.getByRole("button", { name: "Manage subscription" }).click();
    await expect
      .poll(async () => (await invokeCalls(page)).map((c) => c.cmd))
      .toContain("open_hosted_portal");
  });

  test("with the community credit and no subscription, it offers to subscribe", async ({
    page,
  }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_hosted_account: account("signed_in"),
      get_hosted_usage: usage({
        plan: null,
        usedSeconds: 0,
        limitSeconds: 1800,
        planSeconds: 0,
        origin: "community_credit",
        communityCredit: { seconds: 1800, usedSeconds: 0, state: "active" },
        subscription: null,
      }),
      get_hosted_voices: voices,
    });
    await openModels(page);
    const s = section(page);
    await expect(
      s.getByText("Your minutes come from the community credit."),
    ).toBeVisible();
    await expect(
      s.getByRole("button", { name: "Manage subscription" }),
    ).toHaveCount(0);
    await s.getByRole("button", { name: "Subscribe" }).click();
    await expect
      .poll(async () => (await invokeCalls(page)).map((c) => c.cmd))
      .toContain("open_hosted_checkout");
  });

  test("out of minutes, it says so", async ({ page }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_hosted_account: account("signed_in"),
      get_hosted_usage: usage({ usedSeconds: 3600 }),
      get_hosted_voices: voices,
    });
    await openModels(page);
    await expect(
      section(page).getByText(/This month's minutes are used up/),
    ).toBeVisible();
  });

  test("with no account minutes at all, it invites to subscribe", async ({
    page,
  }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_hosted_account: account("signed_in"),
      get_hosted_usage: usage({
        plan: null,
        usedSeconds: 0,
        limitSeconds: 0,
        planSeconds: 0,
        origin: null,
        subscription: null,
      }),
      get_hosted_voices: voices,
    });
    await openModels(page);
    await expect(
      section(page).getByText(/Your account has no minutes yet/),
    ).toBeVisible();
    await expect(
      section(page).getByRole("button", { name: "Subscribe" }),
    ).toBeVisible();
  });

  test("offline, it shows a clear error", async ({ page }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_hosted_account: account("signed_in"),
      get_hosted_usage: { __error: { code: "offline", params: {} } },
      get_hosted_voices: { __error: { code: "offline", params: {} } },
    });
    await openModels(page);
    await expect(
      section(page).getByText(
        "Can't reach fazer.ai. Check your internet connection and try again.",
      ),
    ).toBeVisible();
  });

  test("an expired session asks to sign in again", async ({ page }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_current_model: { model_id: "fazer-ai-voice", revision: 1 },
      get_hosted_account: account("expired"),
    });
    await openModels(page);
    await expect(
      section(page).getByText(
        "Your session expired. Sign in again to keep using the fazer.ai voice.",
      ),
    ).toBeVisible();
    await expect(
      section(page).getByRole("button", { name: "Sign in again" }),
    ).toBeVisible();
    // Signing out stays possible, to leave the expired session.
    await expect(
      section(page).getByRole("button", { name: "Sign out" }),
    ).toBeVisible();
    const calls = await invokeCalls(page);
    expect(calls.map((c) => c.cmd)).not.toContain("get_hosted_usage");
  });

  test("uses the voice, chooses one and signs out", async ({ page }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_hosted_account: account("signed_in", { voice: "ryan" }),
      get_hosted_usage: usage(),
      get_hosted_voices: voices,
      set_hosted_voice: account("signed_in", { voice: "ana" }),
      set_active_model: { model_id: "fazer-ai-voice", revision: 2 },
      "plugin:dialog|ask": true,
    });
    await openModels(page);
    const s = section(page);
    await s.getByRole("button", { name: "Use this voice" }).click();
    await expect
      .poll(async () =>
        (await invokeCalls(page)).find((c) => c.cmd === "set_active_model"),
      )
      .toMatchObject({ args: { modelId: "fazer-ai-voice" } });

    await s.getByRole("button", { name: "Ryan" }).click();
    await page.getByText("Ana", { exact: true }).click();
    await expect
      .poll(async () =>
        (await invokeCalls(page)).find((c) => c.cmd === "set_hosted_voice"),
      )
      .toMatchObject({ args: { voice: "ana" } });

    await s.getByRole("button", { name: "Sign out" }).click();
    await expect
      .poll(async () => (await invokeCalls(page)).map((c) => c.cmd))
      .toContain("sign_out_hosted");
  });

  test("a saved voice the gateway dropped is replaced by the first one", async ({
    page,
  }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_hosted_account: account("signed_in", { voice: "gone" }),
      // The catalog loaded with the account no longer offers "gone".
      get_hosted_usage: usage(),
      get_hosted_voices: voices,
      replace_dropped_hosted_voice: account("signed_in", { voice: "ryan" }),
    });
    await openModels(page);
    await expect
      .poll(async () =>
        (await invokeCalls(page)).find(
          (c) => c.cmd === "replace_dropped_hosted_voice",
        ),
      )
      .toMatchObject({ args: { expected: "gone", voice: "ryan" } });
  });

  test("a voice change after opening Checkout keeps the return from Stripe", async ({
    page,
  }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_hosted_account: account("signed_in", { voice: "ryan" }),
      get_hosted_usage: usage({ subscription: null, origin: "plan" }),
      get_hosted_voices: voices,
      set_hosted_voice: account("signed_in", { voice: "ana" }),
    });
    await mockEvents(page);
    await openModels(page);
    await page.waitForFunction(() =>
      (window as any).__listening("hosted-account-changed"),
    );
    await section(page).getByRole("button", { name: "Subscribe" }).click();
    await expect
      .poll(async () => (await invokeCalls(page)).map((c) => c.cmd))
      .toContain("open_hosted_checkout");
    // The voice changes while the person is in the browser.
    await page.evaluate(() =>
      (window as any).__emit("hosted-account-changed", null),
    );
    await page.waitForTimeout(200);
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await expect
      .poll(async () => (await invokeCalls(page)).map((c) => c.cmd))
      .toContain("refresh_hosted_billing");
  });

  test("a return while Checkout is still opening is not lost", async ({
    page,
  }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro, hostedModel],
      get_hosted_account: account("signed_in"),
      get_hosted_usage: usage({ subscription: null, origin: "plan" }),
      get_hosted_voices: voices,
    });
    // The opener answers late, and the window gets the focus back first.
    await page.addInitScript(() => {
      const internals = (window as any).__TAURI_INTERNALS__;
      const invoke = internals.invoke;
      internals.invoke = async (cmd: string, args: unknown) => {
        if (cmd === "open_hosted_checkout") {
          await new Promise((r) => setTimeout(r, 50));
          window.dispatchEvent(new Event("focus"));
          await new Promise((r) => setTimeout(r, 300));
        }
        return invoke(cmd, args);
      };
    });
    await openModels(page);
    await section(page).getByRole("button", { name: "Subscribe" }).click();
    await expect
      .poll(async () => (await invokeCalls(page)).map((c) => c.cmd))
      .toContain("refresh_hosted_billing");
  });

  test("a development gateway is named on screen", async ({ page }) => {
    await mockTauri(page, {
      hosted_voice_offered: true,
      get_available_models: [kokoro],
      get_hosted_account: account("signed_out", {
        origin: "http://127.0.0.1:3000",
        custom_origin: true,
      }),
    });
    await openModels(page);
    await expect(
      section(page).getByText("Development gateway: http://127.0.0.1:3000"),
    ).toBeVisible();
  });
});
