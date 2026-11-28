import { test, expect } from "@playwright/test";
import { mockTauri, invokeCalls } from "./tauri-mock";

const sections = ["General", "Models", "Advanced", "History", "About"];

test.describe("Settings UI (mocked Tauri backend)", () => {
  test.beforeEach(async ({ page }) => {
    await mockTauri(page);
  });

  test("main window renders and loads settings from the backend", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));

    await page.goto("/");
    for (const section of sections) {
      await expect(
        page.getByText(section, { exact: true }).first(),
      ).toBeVisible();
    }

    const calls = await invokeCalls(page);
    expect(calls.map((c) => c.cmd)).toContain("get_app_settings");
    expect(errors).toEqual([]);
  });

  test("every sidebar section renders without crashing", async ({ page }) => {
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));

    await page.goto("/");
    for (const section of sections) {
      await page.getByText(section, { exact: true }).first().click();
      await expect(page.locator("#root")).not.toBeEmpty();
    }
    expect(errors).toEqual([]);
  });

  test("initial snapshots are asked for only once their events are heard", async ({
    page,
  }) => {
    await page.goto("/");
    await page.getByText("History", { exact: true }).first().click();
    await expect(page.locator("#root")).not.toBeEmpty();
    // An event between the snapshot and the listener would be lost, so
    // each listener is registered before its snapshot is requested.
    const pairs: [string, string][] = [
      ["model-state-changed", "get_tts_model_status"],
      ["model-deleted", "get_available_models"],
      ["history-updated", "get_history_entries"],
    ];
    await expect
      .poll(async () => {
        const cmds = (await invokeCalls(page)).map((c: any) =>
          c.cmd === "plugin:event|listen" ? `listen:${c.args.event}` : c.cmd,
        );
        return pairs.map(([event, snapshot]) => {
          const heard = cmds.indexOf(`listen:${event}`);
          const asked = cmds.indexOf(snapshot);
          return `${snapshot}: ${heard >= 0 && asked > heard ? "after" : `listen ${heard}, asked ${asked}`}`;
        });
      })
      .toEqual(pairs.map(([, snapshot]) => `${snapshot}: after`));
  });
});
