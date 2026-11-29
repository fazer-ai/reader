import { test, expect, type Page } from "@playwright/test";
import { mockTauri } from "./tauri-mock";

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
    await radio(page, "OpenAI").click();
    await expect(radio(page, "OpenAI")).toHaveAttribute("aria-checked", "true");
    await expect(page.getByLabel("Base URL")).toHaveValue(
      "https://api.openai.com/v1",
    );
    await expect(page.getByLabel("Model", { exact: true })).toHaveValue(
      "gpt-4o-mini-tts",
    );
    await expect(page.getByText("marin", { exact: true })).toBeVisible();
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
        "Runs on your computer. Open Kokoro-FastAPI before testing.",
      ),
    ).toBeVisible();

    await page.getByLabel("Base URL").fill("https://tts.example.com/v1");
    await expect(radio(page, "Custom")).toHaveAttribute("aria-checked", "true");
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
        "Runs on your computer. Open Ollama before testing. Change the model to one you downloaded in Ollama.",
      ),
    ).toBeVisible();

    await radio(page, "OpenAI").click();
    await expect(page.getByLabel("Model", { exact: true })).toHaveValue(
      "gpt-6-luna",
    );
  });
});
