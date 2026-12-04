import { test, expect } from "@playwright/test";
import { mockTauri, invokeCalls } from "./tauri-mock";

const model = (overrides: Record<string, unknown>) => ({
  description: "",
  filename: "",
  url: null,
  size_mb: 115,
  is_downloaded: false,
  is_downloading: false,
  partial_size: 0,
  is_directory: true,
  engine_type: "Kokoro",
  accuracy_score: 0.8,
  speed_score: 0.85,
  is_recommended: false,
  supported_languages: ["en"],
  is_custom: false,
  components: [],
  ...overrides,
});

const models = [
  model({
    id: "kokoro",
    name: "Kokoro-82M",
    description: "Fast and accurate",
    is_downloaded: true,
    is_recommended: true,
  }),
];

async function openModels(page: import("@playwright/test").Page) {
  await page.goto("/");
  await page.getByText("Models", { exact: true }).first().click();
  await expect(page.getByText("Kokoro-82M").first()).toBeVisible();
}

test.describe("Models page", () => {
  test("lists Kokoro without Piper, search or Hugging Face import", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: models,
      get_current_model: { model_id: "kokoro", revision: 1 },
    });
    await openModels(page);
    await expect(page.getByPlaceholder("Search models")).toHaveCount(0);
    await expect(page.getByTestId("hf-add-form")).toHaveCount(0);
    await expect(page.getByText("Add from Hugging Face")).toHaveCount(0);

    const calls = await invokeCalls(page);
    expect(calls.map((c) => c.cmd)).not.toContain("refresh_model_catalog");
  });

  test("lists the Mac voices with the models it has, never to delete", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: [
        ...models,
        model({
          id: "apple-voices",
          name: "Mac voices",
          size_mb: 0,
          is_downloaded: true,
          is_directory: false,
          engine_type: "AppleSystem",
          accuracy_score: 0,
          speed_score: 0,
        }),
      ],
      get_current_model: { model_id: "apple-voices", revision: 1 },
    });
    await openModels(page);
    const card = page
      .getByRole("button")
      .filter({ hasText: "The voices installed on this Mac, no download" });
    await expect(card).toBeVisible();
    await expect(card.getByText("Mac voices")).toBeVisible();
    await expect(card.getByRole("button")).toHaveCount(0);
    await expect(page.getByText("Available models")).toHaveCount(0);
  });
});

/**
 * Lets the test emit backend events and hold `get_tts_model_status` until
 * it answers with a given snapshot. Layered over mockTauri.
 */
async function mockModelEvents(page: import("@playwright/test").Page) {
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
    let answerStatus: (snapshot: unknown) => void = () => {};
    w.__statusAsked = false;
    w.__answerStatus = (snapshot: unknown) => answerStatus(snapshot);
    w.__emit = (event: string, payload: unknown) => {
      for (const l of listeners.filter((l) => l.event === event))
        callbacks.get(l.handler)?.({ event, id: l.handler, payload });
    };
    w.__listening = (event: string) => listeners.some((l) => l.event === event);
    const invoke = internals.invoke;
    internals.invoke = async (cmd: string, args: any) => {
      if (cmd === "plugin:event|listen") {
        // As in the app, a listener hears events only once its
        // registration went through (`__listenDelayMs` slows that down).
        const delay = w.__listenDelayMs ?? 0;
        if (delay > 0) await new Promise((r) => setTimeout(r, delay));
        listeners.push({ event: args.event, handler: args.handler });
      }
      if (cmd === "get_tts_model_status") {
        w.__statusAsked = true;
        return new Promise((resolve) => (answerStatus = resolve));
      }
      return invoke(cmd, args);
    };
  });
}

const lifecycle = (
  event_type: string,
  generation: number,
  attempt: number,
) => ({
  event_type,
  model_id: event_type === "unloaded" ? null : "kokoro",
  model_name: null,
  error: null,
  generation,
  attempt,
});

const statusDot = (page: import("@playwright/test").Page) =>
  page.locator('button[title^="Model status"] > div').first();

test.describe("Model status", () => {
  test("a status answer older than the events does not undo them", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: models,
      get_current_model: { model_id: "kokoro", revision: 1 },
    });
    await mockModelEvents(page);
    await page.goto("/");
    await page.waitForFunction(
      () =>
        (window as any).__statusAsked &&
        (window as any).__listening("model-state-changed"),
    );
    // The status was read while the model was loading, and its answer
    // arrives after the load finished.
    await page.evaluate(
      ([started, loaded]) => {
        const w = window as any;
        w.__emit("model-state-changed", started);
        w.__emit("model-state-changed", loaded);
      },
      [lifecycle("loading_started", 3, 1), lifecycle("loaded", 3, 1)],
    );
    await expect(statusDot(page)).toHaveClass(/bg-green-400/);
    await page.evaluate(
      (snapshot) => (window as any).__answerStatus(snapshot),
      lifecycle("loading_started", 3, 1),
    );
    await page.waitForTimeout(200);
    await expect(statusDot(page)).toHaveClass(/bg-green-400/);
  });

  test("a load that finishes while the first status is asked is not missed", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: models,
      get_current_model: { model_id: "kokoro", revision: 1 },
    });
    await mockModelEvents(page);
    // Registering a listener is slow, and the moment the status is asked,
    // the load finishes.
    await page.addInitScript(() => {
      const w = window as any;
      w.__listenDelayMs = 300;
      const invoke = w.__TAURI_INTERNALS__.invoke;
      w.__TAURI_INTERNALS__.invoke = (cmd: string, args: any) => {
        if (cmd === "get_tts_model_status")
          w.__emit("model-state-changed", {
            event_type: "loaded",
            model_id: "kokoro",
            model_name: null,
            error: null,
            generation: 3,
            attempt: 1,
          });
        return invoke(cmd, args);
      };
    });
    await page.goto("/");
    await page.waitForFunction(() => (window as any).__statusAsked);
    // The status was read just before the load finished.
    await page.evaluate(
      (snapshot) => (window as any).__answerStatus(snapshot),
      lifecycle("loading_started", 3, 1),
    );
    await page.waitForTimeout(200);
    await expect(statusDot(page)).toHaveClass(/bg-green-400/);
  });

  test("the status answer alone shows a loaded model", async ({ page }) => {
    await mockTauri(page, {
      get_available_models: models,
      get_current_model: { model_id: "kokoro", revision: 1 },
    });
    await mockModelEvents(page);
    await page.goto("/");
    await page.waitForFunction(() => (window as any).__statusAsked);
    await page.evaluate(
      (snapshot) => (window as any).__answerStatus(snapshot),
      lifecycle("loaded", 1, 1),
    );
    await expect(statusDot(page)).toHaveClass(/bg-green-400/);
  });
});

test.describe("Downloads the app starts on its own", () => {
  const canoraAndKokoro = [
    model({
      id: "canora-portuguese",
      name: "Canora Portuguese",
      is_downloaded: true,
      supported_languages: ["pt-BR"],
    }),
    model({ id: "kokoro", name: "Kokoro-82M", is_downloading: true }),
  ];

  // The app downloads Kokoro to read English next to Canora: when it
  // finishes, Canora stays selected.
  test("a download the user did not start does not select the model", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: canoraAndKokoro,
      get_current_model: { model_id: "canora-portuguese", revision: 1 },
      set_active_model: { model_id: "kokoro", revision: 2 },
    });
    await mockModelEvents(page);
    await page.goto("/");
    await page.waitForFunction(() =>
      (window as any).__listening("model-download-complete"),
    );
    await page.evaluate(() =>
      (window as any).__emit("model-download-complete", "kokoro"),
    );
    await page.waitForTimeout(900);
    const calls = await invokeCalls(page);
    expect(calls.map((c) => c.cmd)).not.toContain("set_active_model");
  });

  test("a download the user started selects the model when it ends", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: canoraAndKokoro.map((m) => ({
        ...m,
        is_downloading: false,
      })),
      get_current_model: { model_id: "canora-portuguese", revision: 1 },
      set_active_model: { model_id: "kokoro", revision: 2 },
      download_model: null,
    });
    await mockModelEvents(page);
    await page.goto("/");
    await page.waitForFunction(() =>
      (window as any).__listening("model-download-complete"),
    );
    await page.evaluate(async () => {
      const { useModelStore } = await import("/src/stores/modelStore.ts");
      await useModelStore.getState().downloadModel("kokoro");
      (window as any).__emit("model-download-complete", "kokoro");
    });
    await expect
      .poll(async () => (await invokeCalls(page)).map((c) => c.cmd))
      .toContain("set_active_model");
  });
});

test.describe("A download that fails", () => {
  // The app downloads Kokoro to read English and the connection drops: the
  // progress it showed goes away.
  test("a failed download the app started clears its progress", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: models,
      get_current_model: { model_id: "kokoro", revision: 1 },
    });
    await mockModelEvents(page);
    await page.goto("/");
    await page.waitForFunction(
      () =>
        (window as any).__listening("model-download-progress") &&
        (window as any).__listening("model-download-failed"),
    );
    await page.evaluate(() =>
      (window as any).__emit("model-download-progress", {
        model_id: "canora-portuguese",
        downloaded: 10,
        total: 100,
        percentage: 10,
      }),
    );
    await expect(page.getByText("Downloading 10%")).toBeVisible();
    await page.evaluate(() =>
      (window as any).__emit("model-download-failed", {
        model_id: "canora-portuguese",
        error: "The connection stopped: no data for 30 s",
      }),
    );
    await expect(page.getByText("Downloading 10%")).toHaveCount(0);
  });
});
