import { test, expect, type Page } from "@playwright/test";
import { mockTauri, invokeCalls } from "./tauri-mock";

const DEFAULT_PROMPT = "Rewrite the passage so it reads well aloud.";

interface MockState {
  settings: Record<string, unknown>;
  hasKey: boolean;
  /** When set, the next save is refused with this message. */
  saveError?: string;
}

/**
 * Stateful fake for the preprocessing commands, layered over mockTauri.
 * `__gate(cmd)` holds every later call to `cmd` until `__open(cmd)`.
 */
async function mockPreprocess(page: Page, initial: MockState) {
  await mockTauri(page);
  await page.addInitScript(
    ({ initial, defaultPrompt }) => {
      const w = window as any;
      const state = JSON.parse(JSON.stringify(initial));
      // Keys are bound to the endpoint's origin, as in the backend.
      const originOf = (url: string): string | null => {
        try {
          const parsed = new URL(url.trim());
          return /^https?:$/.test(parsed.protocol) ? parsed.origin : null;
        } catch {
          return null;
        }
      };
      const keys = new Set<string>();
      const initialOrigin = originOf(state.settings.base_url ?? "");
      if (state.hasKey && initialOrigin) keys.add(initialOrigin);
      const gates: Record<
        string,
        { promise: Promise<void>; resolve: () => void }
      > = {};
      w.__gate = (cmd: string) => {
        let resolve = () => {};
        const promise = new Promise<void>((r) => (resolve = r));
        gates[cmd] = { promise, resolve };
      };
      w.__open = (cmd: string) => {
        gates[cmd]?.resolve();
        delete gates[cmd];
      };
      w.__failNextSave = (message: string) => (state.saveError = message);
      const cache = { enabled: true, size_bytes: 0, entries: 0 };
      const handlers: Record<string, (args: any) => unknown> = {
        get_llm_preprocess_settings: () => ({
          settings: { ...state.settings },
          has_api_key: keys.has(originOf(state.settings.base_url) ?? ""),
        }),
        get_default_llm_preprocess_prompt: () => defaultPrompt,
        get_preprocess_cache_status: () => ({ ...cache }),
        set_preprocess_cache_enabled: ({ enabled }) => {
          cache.enabled = enabled;
          return { ...cache };
        },
        clear_preprocess_cache: () => {
          cache.size_bytes = 0;
          cache.entries = 0;
          return { ...cache };
        },
        set_llm_preprocess_settings: ({ settings, apiKey }) => {
          if (state.saveError) {
            const message = state.saveError;
            delete state.saveError;
            throw message;
          }
          const next = originOf(settings.base_url);
          const previous = originOf(state.settings.base_url);
          if (apiKey !== null && apiKey !== "" && !next) {
            throw "Set a valid base URL before the API key: the key is bound to it.";
          }
          if (apiKey === "" && next) keys.delete(next);
          else if (apiKey && next) keys.add(next);
          if (previous && previous !== next) keys.delete(previous);
          state.settings = { ...settings };
          return null;
        },
      };
      const base = w.__TAURI_INTERNALS__.invoke;
      w.__TAURI_INTERNALS__.invoke = async (cmd: string, args: any) => {
        if (!(cmd in handlers)) return base(cmd, args);
        w.__invokeCalls.push({ cmd, args });
        const gate = gates[cmd];
        if (gate) await gate.promise;
        return handlers[cmd](args);
      };
    },
    { initial, defaultPrompt: DEFAULT_PROMPT },
  );
}

const savedLocal: MockState = {
  settings: {
    enabled: true,
    base_url: "http://127.0.0.1:11434/v1",
    model: "qwen3:4b",
    system_prompt: null,
    timeout_ms: 8000,
  },
  hasKey: true,
};

const openSection = async (page: Page) => {
  await page.goto("/");
  await page.getByText("Preprocessing", { exact: true }).first().click();
};

const baseUrl = (page: Page) => page.getByLabel("Base URL");
const model = (page: Page) => page.getByLabel("Model", { exact: true });
const prompt = (page: Page) => page.getByLabel("System prompt");
const timeout = (page: Page) => page.getByLabel("Timeout (ms)");
const save = (page: Page) => page.getByRole("button", { name: "Save" });

const saveCalls = async (page: Page) =>
  (await invokeCalls(page)).filter(
    (c) => c.cmd === "set_llm_preprocess_settings",
  ) as { cmd: string; args: { settings: any; apiKey: string | null } }[];

test.describe("LLM preprocessing settings", () => {
  test("stays locked until the saved config arrives, then shows it", async ({
    page,
  }) => {
    await mockPreprocess(page, savedLocal);
    await page.addInitScript(() =>
      (window as any).__gate("get_llm_preprocess_settings"),
    );
    await openSection(page);

    await expect(baseUrl(page)).toBeDisabled();
    await expect(save(page)).toBeDisabled();
    await expect(
      page.getByText("the text you select is sent to the server", {
        exact: false,
      }),
    ).toBeVisible();

    await page.evaluate(() =>
      (window as any).__open("get_llm_preprocess_settings"),
    );
    await expect(baseUrl(page)).toBeEnabled();
    await expect(baseUrl(page)).toHaveValue("http://127.0.0.1:11434/v1");
    await expect(model(page)).toHaveValue("qwen3:4b");
    await expect(timeout(page)).toHaveValue("8000");
    await expect(page.getByTestId("preprocess-key-saved")).toHaveText(
      "Key saved",
    );
  });

  test("the saved key is kept, changed or removed on purpose", async ({
    page,
  }) => {
    await mockPreprocess(page, savedLocal);
    await openSection(page);
    await expect(baseUrl(page)).toBeEnabled();

    // Keep: null.
    await save(page).click();
    await expect(page.getByText("Settings saved.")).toBeVisible();

    // Change with nothing typed is refused before the backend.
    await page.getByRole("button", { name: "Change" }).click();
    await save(page).click();
    await expect(page.getByRole("alert")).toHaveText(
      "Type the new key, or choose to keep the current one.",
    );
    expect(await saveCalls(page)).toHaveLength(1);

    await page.getByPlaceholder("New API key").fill("sk-new");
    await save(page).click();
    await expect(page.getByText("Settings saved.")).toBeVisible();

    // Remove: "".
    await page.getByRole("button", { name: "Remove" }).click();
    await save(page).click();
    await expect(page.getByText("Settings saved.")).toBeVisible();
    await expect(
      page.getByPlaceholder("Leave empty if the server needs no key"),
    ).toBeVisible();

    const calls = await saveCalls(page);
    expect(calls.map((c) => c.args.apiKey)).toEqual([null, "sk-new", ""]);
    // The key never goes inside the settings object.
    for (const c of calls)
      expect(c.args.settings).not.toHaveProperty("api_key");
  });

  test("keyboard focus stays on the key controls when they change", async ({
    page,
  }) => {
    await mockPreprocess(page, savedLocal);
    await openSection(page);
    await expect(page.getByTestId("preprocess-key-saved")).toBeVisible();

    // Remove, then Undo, from the keyboard: each button disappears, and
    // focus moves to the one that replaces it instead of the page.
    await page.getByRole("button", { name: "Remove" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("button", { name: "Undo" })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("preprocess-key-saved")).toBeVisible();
    await expect(page.getByRole("button", { name: "Change" })).toBeFocused();
    // Change, then keep the current key.
    await page.keyboard.press("Enter");
    await expect(page.getByPlaceholder("New API key")).toBeFocused();
    await page.getByRole("button", { name: "Keep current" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("button", { name: "Change" })).toBeFocused();

    // Going without a key on another server, then undoing it.
    await baseUrl(page).fill("https://llm.example.com/v1");
    await page.getByRole("button", { name: "Go without a key" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("button", { name: "Undo" })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.getByPlaceholder("New API key")).toBeFocused();
  });

  test("moving to another server asks for a new key or none", async ({
    page,
  }) => {
    await mockPreprocess(page, savedLocal);
    await openSection(page);
    await expect(page.getByTestId("preprocess-key-saved")).toBeVisible();

    // Same origin, other path: the key stays.
    await baseUrl(page).fill("http://127.0.0.1:11434/api/v1");
    await expect(page.getByTestId("preprocess-key-saved")).toBeVisible();

    await baseUrl(page).fill("https://llm.example.com/v1");
    await expect(
      page.getByTestId("preprocess-key-origin-changed"),
    ).toContainText("http://127.0.0.1:11434");
    await save(page).click();
    await expect(page.getByRole("alert")).toContainText(
      "The saved key only works with http://127.0.0.1:11434",
    );
    expect(await saveCalls(page)).toHaveLength(0);

    await page.getByRole("button", { name: "Go without a key" }).click();
    await expect(
      page.getByText("The saved key will be removed when you save."),
    ).toBeVisible();
    await save(page).click();
    await expect(page.getByText("Settings saved.")).toBeVisible();
    // Reloaded from the backend: no key for the new origin.
    await expect(
      page.getByPlaceholder("Leave empty if the server needs no key"),
    ).toBeVisible();

    // Moving with a new key sends it.
    await baseUrl(page).fill("https://other.example.com/v1");
    await page
      .getByPlaceholder("Leave empty if the server needs no key")
      .fill("sk-other");
    await save(page).click();
    await expect(page.getByTestId("preprocess-key-saved")).toBeVisible();

    const calls = await saveCalls(page);
    expect(calls.map((c) => [c.args.settings.base_url, c.args.apiKey])).toEqual(
      [
        ["https://llm.example.com/v1", ""],
        ["https://other.example.com/v1", "sk-other"],
      ],
    );
  });

  test("refuses credentials in the URL and a key without a URL", async ({
    page,
  }) => {
    await mockPreprocess(page, {
      settings: { enabled: false, base_url: "", model: "", timeout_ms: 8000 },
      hasKey: false,
    });
    await openSection(page);
    await expect(baseUrl(page)).toBeEnabled();

    await page
      .getByPlaceholder("Leave empty if the server needs no key")
      .fill("sk-new");
    await save(page).click();
    await expect(page.getByRole("alert")).toHaveText(
      "Enter a valid base URL before the API key. The key is tied to that server.",
    );

    for (const url of [
      "https://me:secret@llm.example.com/v1",
      // Not a parseable URL, refused all the same (feature off).
      "me:secret@llm.example.com/v1",
    ]) {
      await baseUrl(page).fill(url);
      await save(page).click();
      await expect(page.getByRole("alert")).toHaveText(
        "The base URL must not contain a user name or password. Put the key in the API key field.",
      );
    }
    expect(await saveCalls(page)).toHaveLength(0);
  });

  test("a typed key does not follow the URL to another server", async ({
    page,
  }) => {
    await mockPreprocess(page, { ...savedLocal, hasKey: false });
    await openSection(page);
    await baseUrl(page).fill("https://a.example/v1");
    await page
      .getByPlaceholder("Leave empty if the server needs no key")
      .fill("sk-a");
    await baseUrl(page).fill("https://b.example/v1");
    await expect(page.getByTestId("preprocess-typed-key-moved")).toContainText(
      "https://a.example",
    );
    await save(page).click();
    await expect(page.getByRole("alert")).toContainText(
      "The key you typed was meant for https://a.example",
    );
    expect(await saveCalls(page)).toHaveLength(0);

    // A stray keystroke does not authorize the key for B.
    const keyField = page.getByPlaceholder(
      "Leave empty if the server needs no key",
    );
    await keyField.press("End");
    await keyField.pressSequentially(" ");
    await expect(page.getByTestId("preprocess-typed-key-moved")).toBeVisible();

    await page
      .getByRole("button", { name: "Use it with https://b.example" })
      .click();
    await save(page).click();
    await expect(page.getByText("Settings saved.")).toBeVisible();
    const calls = await saveCalls(page);
    expect(calls.map((c) => [c.args.settings.base_url, c.args.apiKey])).toEqual(
      [["https://b.example/v1", "sk-a"]],
    );
  });

  test("the draft survives a trip to another section", async ({ page }) => {
    await mockPreprocess(page, savedLocal);
    await openSection(page);
    await model(page).fill("llama3.2");
    await page.getByRole("button", { name: "Change" }).click();
    await page.getByPlaceholder("New API key").fill("sk-draft");
    await page.getByText("About", { exact: true }).first().click();
    await page.getByText("Preprocessing", { exact: true }).first().click();
    await expect(model(page)).toHaveValue("llama3.2");
    await expect(page.getByPlaceholder("New API key")).toHaveValue("sk-draft");
    const reads = (await invokeCalls(page)).filter(
      (c) => c.cmd === "get_llm_preprocess_settings",
    );
    expect(reads).toHaveLength(1);
  });

  test("an edit clears the saved message", async ({ page }) => {
    await mockPreprocess(page, savedLocal);
    await openSection(page);
    await save(page).click();
    await expect(page.getByText("Settings saved.")).toBeVisible();
    await model(page).fill("other");
    await expect(page.getByText("Settings saved.")).toHaveCount(0);
  });

  test("the switch has an accessible name", async ({ page }) => {
    await mockPreprocess(page, savedLocal);
    await openSection(page);
    await expect(
      page.getByRole("checkbox", { name: "Preprocess with an LLM" }),
    ).toHaveCount(1);
  });

  test("shows the default prompt and restores it as null", async ({ page }) => {
    await mockPreprocess(page, savedLocal);
    await openSection(page);
    await expect(prompt(page)).toHaveValue(DEFAULT_PROMPT);
    const badge = page.getByText("Default", { exact: true });
    await expect(badge).toBeVisible();

    await prompt(page).fill("Spell out every number.");
    await expect(badge).toHaveCount(0);
    await save(page).click();
    await expect(page.getByText("Settings saved.")).toBeVisible();

    await page.getByRole("button", { name: "Restore default" }).click();
    await expect(prompt(page)).toHaveValue(DEFAULT_PROMPT);
    await expect(badge).toBeVisible();
    await save(page).click();
    await expect(page.getByText("Settings saved.")).toBeVisible();

    const calls = await saveCalls(page);
    expect(calls.map((c) => c.args.settings.system_prompt)).toEqual([
      "Spell out every number.",
      null,
    ]);
  });

  test("validates the timeout and the endpoint before saving", async ({
    page,
  }) => {
    await mockPreprocess(page, { ...savedLocal, hasKey: false });
    await openSection(page);
    await expect(baseUrl(page)).toBeEnabled();

    await timeout(page).fill("100");
    await save(page).click();
    await expect(page.getByRole("alert")).toHaveText(
      "The timeout must be a whole number from 500 to 60000 ms.",
    );

    await timeout(page).fill("1500");
    await baseUrl(page).fill("http://llm.example.com/v1");
    await page
      .getByPlaceholder("Leave empty if the server needs no key")
      .fill("sk-secret");
    await save(page).click();
    await expect(page.getByRole("alert")).toContainText("Use https");
    expect(await saveCalls(page)).toHaveLength(0);
  });

  test("shows backend errors instead of swallowing them", async ({ page }) => {
    await mockPreprocess(page, { ...savedLocal, hasKey: false });
    await openSection(page);
    await expect(baseUrl(page)).toBeEnabled();
    await page.evaluate(() =>
      (window as any).__failNextSave(
        "Cannot save the API key in the system keychain (access denied). Nothing was saved: the key is never stored in the settings file.",
      ),
    );
    await page
      .getByPlaceholder("Leave empty if the server needs no key")
      .fill("sk-new");
    await save(page).click();
    await expect(page.getByRole("alert")).toContainText(
      "Could not save: The system keychain refused the key",
    );
    await expect(page.getByRole("alert")).toContainText("access denied");
    // The typed key stays, so the person can try again.
    await expect(
      page.getByPlaceholder("Leave empty if the server needs no key"),
    ).toHaveValue("sk-new");
  });
});
