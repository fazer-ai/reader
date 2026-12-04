import { test, expect, type Page } from "@playwright/test";
import { mockTauri, invokeCalls } from "./tauri-mock";

const kokoro = {
  id: "kokoro",
  name: "Kokoro-82M",
  description: "",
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
  supported_languages: ["en", "pt"],
  is_custom: false,
  components: [],
};

const voicesByLanguage = [
  { language: "pt-BR", voices: ["pf_dora", "pm_alex"] },
  { language: "en-US", voices: ["af_heart", "am_michael"] },
  { language: "en-GB", voices: [] },
  { language: "es", voices: ["ef_dora"] },
  { language: "fr", voices: [] },
  { language: "it", voices: [] },
  { language: "hi", voices: [] },
  { language: "ja", voices: [] },
  { language: "zh", voices: [] },
];

async function openGeneral(page: Page, overrides: Record<string, unknown>) {
  await mockTauri(page, {
    get_available_models: [kokoro],
    get_current_model: { model_id: "kokoro", revision: 1 },
    get_voices_by_language: voicesByLanguage,
    ...overrides,
  });
  await page.goto("/");
  await page.getByText("General", { exact: true }).first().click();
}

test.describe("Reading languages", () => {
  test("a main and a second language, each with its own voice", async ({
    page,
  }) => {
    await openGeneral(page, {});
    await expect(page.getByText("Reading languages")).toBeVisible();
    await expect(page.locator("#primary-language")).toHaveText(
      /Brazilian Portuguese/,
    );
    await expect(page.locator("#secondary-language")).toHaveText(
      /American English/,
    );
    await expect(
      page.getByText("Voice for Brazilian Portuguese"),
    ).toBeVisible();
    await expect(page.getByText("Voice for American English")).toBeVisible();

    // The voice list holds only the voices of that language.
    await page.locator("#primary-voice").click();
    await expect(page.getByText("Dora (female)")).toBeVisible();
    await expect(page.getByText("Alex (male)")).toBeVisible();
    await expect(page.getByText("Heart (female)")).toHaveCount(0);
    await page.getByText("Alex (male)").click();

    // The second language list leaves out the main one, and has "None".
    await page.locator("#secondary-language").click();
    await expect(page.getByRole("button", { name: "None" })).toBeVisible();
    await page.getByRole("button", { name: "Spanish" }).click();

    const calls = await invokeCalls(page);
    expect(calls).toContainEqual({
      cmd: "change_primary_voice_setting",
      args: { voice: "pm_alex" },
    });
    expect(calls).toContainEqual({
      cmd: "change_secondary_language_setting",
      args: { language: "es" },
    });
  });

  test("an English main language offers no second English", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: [kokoro],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_voices_by_language: voicesByLanguage,
      get_app_settings: {
        ...(await import("./tauri-mock")).defaultSettings,
        primary_language: "en-US",
        secondary_language: "pt-BR",
      },
    });
    await page.goto("/");
    await page.getByText("General", { exact: true }).first().click();
    await page.locator("#secondary-language").click();
    await expect(page.getByRole("button", { name: "Spanish" })).toBeVisible();
    await expect(
      page.getByRole("button", { name: "British English" }),
    ).toHaveCount(0);
  });

  test("a voice the backend refuses is replaced by what is saved", async ({
    page,
  }) => {
    await openGeneral(page, {
      change_primary_voice_setting: { __error: "refused" },
    });
    const reads = async () =>
      (await invokeCalls(page)).filter((c) => c.cmd === "get_app_settings")
        .length;
    const before = await reads();
    await page.locator("#primary-voice").click();
    await page.getByText("Alex (male)").click();
    await expect.poll(reads).toBeGreaterThan(before);
    await expect(page.locator("#primary-voice")).toHaveText(/Automatic/);
  });

  test("a language the model has no voice for is pointed out", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_available_models: [kokoro],
      get_current_model: { model_id: "kokoro", revision: 1 },
      get_voices_by_language: voicesByLanguage,
      get_app_settings: {
        ...(await import("./tauri-mock")).defaultSettings,
        secondary_language: "ja",
      },
    });
    await page.goto("/");
    await page.getByText("General", { exact: true }).first().click();
    await expect(
      page.getByText(
        "Kokoro-82M has no voice for Japanese. Those passages are read by another voice of the model, with Japanese pronunciation.",
      ),
    ).toBeVisible();
  });

  test("the Mac voices list each language's voices by quality and point to the better ones", async ({
    page,
  }) => {
    const mac = {
      ...kokoro,
      id: "apple-voices",
      name: "Mac voices",
      filename: "apple-voices",
      size_mb: 0,
      is_directory: false,
      engine_type: "AppleSystem",
      accuracy_score: 0,
      speed_score: 0,
      is_recommended: false,
    };
    const luciana =
      "apple:pt-BR:default:com.apple.voice.compact.pt-BR.Luciana:Luciana";
    const samantha =
      "apple:en-US:premium:com.apple.voice.premium.en-US.Samantha:Samantha";
    await mockTauri(page, {
      get_available_models: [mac],
      get_current_model: { model_id: "apple-voices", revision: 1 },
      get_voices_by_language: voicesByLanguage.map((entry) =>
        entry.language === "pt-BR"
          ? { ...entry, voices: [luciana] }
          : entry.language === "en-US"
            ? { ...entry, voices: [samantha] }
            : { ...entry, voices: [] },
      ),
    });
    await page.goto("/");
    await page.getByText("General", { exact: true }).first().click();
    await page.locator("#primary-voice").click();
    await expect(page.getByText("Luciana (Basic)")).toBeVisible();
    await expect(page.getByText("Samantha (Premium)")).toHaveCount(0);
    await page.getByText("Luciana (Basic)").click();

    // Only the basic Portuguese voice: the better ones are a download away.
    await expect(
      page.getByText(
        /Only the basic Brazilian Portuguese voice is installed on this Mac/,
      ),
    ).toBeVisible();
    await page.getByRole("button", { name: "Open Spoken Content" }).click();
    await expect(page.getByText(/model, with .* pronunciation/)).toHaveCount(0);

    const calls = await invokeCalls(page);
    expect(calls).toContainEqual({
      cmd: "change_primary_voice_setting",
      args: { voice: luciana },
    });
    expect(calls.map((c) => c.cmd)).toContain("open_mac_voice_settings");
  });

  test("a language with no Mac voice says so, without the Kokoro pronunciation note", async ({
    page,
  }) => {
    const mac = { ...kokoro, id: "apple-voices", engine_type: "AppleSystem" };
    await mockTauri(page, {
      get_available_models: [mac],
      get_current_model: { model_id: "apple-voices", revision: 1 },
      get_voices_by_language: voicesByLanguage.map((entry) =>
        entry.language === "pt-BR"
          ? {
              ...entry,
              voices: [
                "apple:pt-BR:enhanced:com.apple.voice.enhanced.pt-BR.Luciana:Luciana",
              ],
            }
          : { ...entry, voices: [] },
      ),
    });
    await page.goto("/");
    await page.getByText("General", { exact: true }).first().click();
    await expect(
      page.getByText(
        "No Mac voice for American English is installed. Those passages are read by the main voice, with its own pronunciation.",
      ),
    ).toBeVisible();
    await expect(
      page.getByText(/Only the basic Brazilian Portuguese voice/),
    ).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: "Open Spoken Content" }),
    ).toBeVisible();
  });

  test("each language with only the basic Mac voice gets its notice, and a saved voice shows under its new name", async ({
    page,
  }) => {
    const mac = { ...kokoro, id: "apple-voices", engine_type: "AppleSystem" };
    const luciana =
      "apple:pt-BR:default:com.apple.voice.compact.pt-BR.Luciana:Luciana";
    await mockTauri(page, {
      get_available_models: [mac],
      get_current_model: { model_id: "apple-voices", revision: 1 },
      get_voices_by_language: voicesByLanguage.map((entry) =>
        entry.language === "pt-BR"
          ? { ...entry, voices: [luciana] }
          : entry.language === "en-US"
            ? {
                ...entry,
                voices: [
                  "apple:en-US:default:com.apple.voice.compact.en-US.Samantha:Samantha",
                ],
              }
            : { ...entry, voices: [] },
      ),
      get_app_settings: {
        ...(await import("./tauri-mock")).defaultSettings,
        primary_voice:
          "apple:pt-BR:default:com.apple.voice.compact.pt-BR.Luciana:Luciana (Brasil)",
        secondary_voice: "af_heart",
      },
    });
    await page.goto("/");
    await page.getByText("General", { exact: true }).first().click();
    await expect(
      page.getByText(/Only the basic Brazilian Portuguese voice/),
    ).toBeVisible();
    await expect(
      page.getByText(/Only the basic American English voice/),
    ).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Open Spoken Content" }),
    ).toHaveCount(1);
    await expect(page.locator("#primary-voice")).toHaveText(
      /Luciana \(Basic\)/,
    );
    await expect(page.locator("#secondary-voice")).toHaveText(/Automatic/);
  });

  test("the Mac voices are read again when the window comes back to the front", async ({
    page,
  }) => {
    const mac = { ...kokoro, id: "apple-voices", engine_type: "AppleSystem" };
    await mockTauri(page, {
      get_available_models: [mac],
      get_current_model: { model_id: "apple-voices", revision: 1 },
      get_voices_by_language: voicesByLanguage,
    });
    await page.goto("/");
    await page.getByText("General", { exact: true }).first().click();
    const reads = async () =>
      (await invokeCalls(page)).filter(
        (c) => c.cmd === "get_voices_by_language",
      ).length;
    await expect.poll(reads).toBeGreaterThan(0);
    const before = await reads();
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await expect.poll(reads).toBeGreaterThan(before);
  });

  test("the pronunciation page names no language in its titles", async ({
    page,
  }) => {
    await mockTauri(page, {
      get_normalizer_languages: ["pt-BR"],
      get_pronunciation_rules: [],
    });
    await page.goto("/");
    await page.getByText("Pronunciation", { exact: true }).first().click();
    await expect(
      page.getByRole("heading", { name: /numbers and dates/i }),
    ).toBeVisible();
    // The description names no language: the supported ones sit behind
    // the info icon, so a new normalizer changes no sentence.
    await expect(
      page.getByText(/in the supported languages/).first(),
    ).toBeVisible();
    await expect(page.getByText(/Brazilian Portuguese/)).toHaveCount(0);
    await page
      .getByRole("button", { name: "Supported languages" })
      .first()
      .hover();
    await expect(
      page.getByText("Supported languages: Brazilian Portuguese."),
    ).toBeVisible();
    // A click after the hover keeps it open, and Escape closes it.
    const icon = page.getByRole("button", { name: "Supported languages" });
    await icon.first().click();
    await expect(
      page.getByRole("tooltip", {
        name: "Supported languages: Brazilian Portuguese.",
      }),
    ).toBeVisible();
    await expect(icon.first()).toHaveAccessibleDescription(
      "Supported languages: Brazilian Portuguese.",
    );
    await icon.first().press("Escape");
    await expect(page.getByRole("tooltip")).toHaveCount(0);
  });
});
