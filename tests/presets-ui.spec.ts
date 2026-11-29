import { test, expect, type Page } from "@playwright/test";
import { mockTauri, invokeCalls } from "./tauri-mock";

const kokoro = {
  id: "kokoro",
  name: "Kokoro-82M",
  description: "",
  filename: "",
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

const radio = (page: Page, name: string) =>
  page.getByRole("radio", { name, exact: true });

test.describe("ready-made services", () => {
  test("a speech service fills the server form, all but the key", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: [kokoro],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_remote_engine_config: null,
    });
    await page.goto("/");
    await page.getByText("Models", { exact: true }).first().click();
    await page
      .getByRole("button", { name: /OpenAI-compatible server/ })
      .click();

    await expect(radio(page, "Custom")).toHaveAttribute("aria-checked", "true");
    await radio(page, "AssemblyAI").click();
    await expect(radio(page, "AssemblyAI")).toHaveAttribute(
      "aria-checked",
      "true",
    );
    await expect(page.getByLabel("Base URL")).toHaveValue(
      "https://tts.us.assemblyai.com/v1/openai",
    );
    await expect(page.getByLabel("Model", { exact: true })).toHaveValue(
      "assemblyai-tts-1",
    );
    await expect(page.getByText("aai-nelson", { exact: true })).toBeVisible();
    await expect(
      page.getByText("This service needs an API key."),
    ).toBeVisible();
    await expect(page.getByPlaceholder("Paste the key")).toHaveValue("");

    await radio(page, "Kokoro-FastAPI").click();
    await expect(page.getByLabel("Base URL")).toHaveValue(
      "http://127.0.0.1:8880/v1",
    );
    await expect(
      page.getByText(
        "Runs on your computer. Keep Kokoro-FastAPI open to use it.",
      ),
    ).toBeVisible();

    await page.getByLabel("Base URL").fill("https://tts.example.com/v1");
    await expect(radio(page, "Custom")).toHaveAttribute("aria-checked", "true");
  });

  test("a key typed for one service is not carried to another", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: [kokoro],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_remote_engine_config: null,
    });
    await page.goto("/");
    await page.getByText("Models", { exact: true }).first().click();
    await page
      .getByRole("button", { name: /OpenAI-compatible server/ })
      .click();

    await radio(page, "AssemblyAI").click();
    await page.getByPlaceholder("Paste the key").fill("sk-assemblyai");
    await radio(page, "Kokoro-FastAPI").click();
    await expect(page.getByPlaceholder("Paste the key")).toHaveValue("");

    // Editing the address by hand after typing the key asks to type it again.
    await radio(page, "AssemblyAI").click();
    await page.getByPlaceholder("Paste the key").fill("sk-assemblyai");
    await page.getByLabel("Base URL").fill("http://127.0.0.1:9999/v1");
    await page.getByRole("button", { name: "Test" }).click();
    await expect(page.getByRole("alert")).toContainText(
      "The key you typed was for https://tts.us.assemblyai.com:443.",
    );
    const calls = await invokeCalls(page);
    expect(calls.map((c) => c.cmd)).not.toContain("test_remote_engine_config");
  });

  test("the services are one stop for the keyboard, moved with the arrows", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: [kokoro],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_remote_engine_config: null,
    });
    await page.goto("/");
    await page.getByText("Models", { exact: true }).first().click();
    await page
      .getByRole("button", { name: /OpenAI-compatible server/ })
      .click();

    await radio(page, "AssemblyAI").click();
    await page.keyboard.press("ArrowRight");
    await expect(radio(page, "Kokoro-FastAPI")).toBeFocused();
    await expect(radio(page, "Kokoro-FastAPI")).toHaveAttribute(
      "aria-checked",
      "true",
    );
    await expect(radio(page, "AssemblyAI")).toHaveAttribute("tabindex", "-1");

    // A typed voice survives going back to the list.
    await page.getByLabel("Voice").click();
    await page.getByRole("button", { name: "Other voice…" }).click();
    await expect(page.getByLabel("Voice")).toBeFocused();
    await page.keyboard.type("af_heart(1)+pf_dora(1)");
    await page.getByRole("button", { name: "Choose from the list" }).click();
    await expect(page.getByLabel("Voice")).toBeFocused();
    await expect(page.getByLabel("Voice")).toHaveText(
      /af_heart\(1\)\+pf_dora\(1\)/,
    );
  });

  test("a saved key is not sent to the service picked after it", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: [kokoro],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_remote_engine_config: {
        base_url: "https://api.openai.com/v1",
        model: "gpt-4o-mini-tts",
        voice: "marin",
        instructions: "",
        has_api_key: true,
        api_key_origin: "https://api.openai.com:443",
        key_cleanup_pending: false,
        pending_removal: false,
        extra_json: "",
        timeout_secs: 120,
        response_format: "pcm",
        pcm_sample_rate: 24000,
      },
    });
    // Before OpenAI's shutdown, whatever day the test runs.
    await page.clock.setFixedTime(new Date("2026-12-01T12:00:00Z"));
    await page.goto("/");
    await page.getByText("Models", { exact: true }).first().click();
    await page
      .getByRole("button", { name: /OpenAI-compatible server/ })
      .click();

    await expect(radio(page, "Custom")).toHaveAttribute("aria-checked", "true");
    await expect(
      page.getByText("OpenAI shuts down gpt-4o-mini-tts on", { exact: false }),
    ).toBeVisible();
    await radio(page, "Kokoro-FastAPI").click();
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByRole("alert")).toContainText(
      "The saved key is only sent to https://api.openai.com:443.",
    );
    const calls = await invokeCalls(page);
    expect(calls.map((c) => c.cmd)).not.toContain("save_remote_engine_config");
  });

  test("a rewriting service fills the preprocessing form", async ({ page }) => {
    await mockTauri(page, {
      get_llm_preprocess_settings: {
        settings: {
          enabled: false,
          base_url: "",
          model: "",
          system_prompt: null,
          timeout_ms: 8000,
        },
        has_api_key: false,
      },
      get_default_llm_preprocess_prompt: "Rewrite the passage.",
      get_preprocess_cache_status: { enabled: true, size_bytes: 0, entries: 0 },
    });
    await page.goto("/");
    await page.getByText("Preprocessing", { exact: true }).first().click();

    await radio(page, "Ollama").click();
    await expect(page.getByLabel("Base URL")).toHaveValue(
      "http://127.0.0.1:11434/v1",
    );
    await expect(page.getByLabel("Model", { exact: true })).toHaveValue(
      "gemma3",
    );
    await expect(
      page.getByText(
        "Runs on your computer. Keep Ollama open to use it. Change the model to one you downloaded in Ollama.",
      ),
    ).toBeVisible();

    await radio(page, "OpenAI").click();
    await expect(page.getByLabel("Model", { exact: true })).toHaveValue(
      "gpt-6-luna",
    );
  });
});
