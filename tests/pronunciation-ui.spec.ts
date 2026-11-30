import { test, expect, type Page } from "@playwright/test";
import { mockTauri, invokeCalls } from "./tauri-mock";

const initialRules = [
  {
    id: "a",
    term: "GitHub",
    replacement: "guit rab",
    case_sensitive: false,
    enabled: true,
  },
  {
    id: "b",
    term: "fazer.ai",
    replacement: "fazer ponto ai",
    case_sensitive: false,
    enabled: true,
  },
  {
    id: "c",
    term: "A B",
    replacement: "a b",
    case_sensitive: false,
    enabled: true,
  },
];

/**
 * Stateful fake for the pronunciation commands, layered over mockTauri.
 * `__gate(cmd)` holds every later call to `cmd` until `__open(cmd)`.
 */
async function mockPronunciation(page: Page) {
  await mockTauri(page);
  await page.addInitScript((rules) => {
    const w = window as any;
    const store = rules.map((r: any) => ({ ...r }));
    let nextId = 1;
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
    const find = (id: string) => store.find((r: any) => r.id === id);
    const handlers: Record<string, (args: any) => unknown> = {
      get_pronunciation_rules: () => store.map((r: any) => ({ ...r })),
      add_pronunciation_rule: ({ input }) => {
        const rule = { id: `n${nextId++}`, enabled: true, ...input };
        store.push(rule);
        return { ...rule };
      },
      update_pronunciation_rule: ({ id, input }) => {
        const rule = find(id);
        Object.assign(rule, {
          term: input.term,
          replacement: input.replacement,
          case_sensitive: input.case_sensitive,
        });
        return { ...rule };
      },
      set_pronunciation_rule_enabled: ({ id, enabled }) => {
        const rule = find(id);
        rule.enabled = enabled;
        return { ...rule };
      },
      remove_pronunciation_rule: ({ id }) => {
        store.splice(store.indexOf(find(id)), 1);
        return null;
      },
      preview_pronunciation: () => null,
      // The backend's canonical keys, reduced to what these tests need:
      // whitespace runs as one space, case ignored. With `__holdChecks`,
      // each answer waits for `__answerCheck(i)`.
      pronunciation_term_is_duplicate: ({ rules, term, editingId }) => {
        const key = (t: string) => t.trim().replace(/\s+/g, " ").toLowerCase();
        const answer = rules.some(
          (r: any) => r.id !== editingId && key(r.term) === key(term),
        );
        if (!w.__holdChecks) return answer;
        return new Promise((resolve) =>
          w.__heldChecks.push(() => resolve(answer)),
        );
      },
    };
    w.__holdChecks = false;
    w.__heldChecks = [];
    w.__answerCheck = (i: number) => w.__heldChecks[i]();
    const base = w.__TAURI_INTERNALS__.invoke;
    w.__TAURI_INTERNALS__.invoke = async (cmd: string, args: any) => {
      if (!(cmd in handlers)) return base(cmd, args);
      w.__invokeCalls.push({ cmd, args });
      const gate = gates[cmd];
      if (gate) await gate.promise;
      return handlers[cmd](args);
    };
  }, initialRules);
}

async function openPronunciation(page: Page) {
  await page.goto("/");
  await page.getByText("Pronunciation", { exact: true }).first().click();
  await expect(page.getByTestId("pronunciation-rule")).toHaveCount(3);
}

const row = (page: Page, term: string) =>
  page.getByTestId("pronunciation-rule").filter({ hasText: term });
const termInput = (page: Page) => page.getByPlaceholder("GitHub");
const replacementInput = (page: Page) => page.getByPlaceholder("git hub");

test.describe("Pronunciation dictionary", () => {
  test.beforeEach(async ({ page }) => {
    await mockPronunciation(page);
  });

  test("a pending save does not wipe a draft started meanwhile", async ({
    page,
  }) => {
    await openPronunciation(page);
    await row(page, "GitHub").getByRole("button", { name: "Edit" }).click();
    await replacementInput(page).fill("guít-râb");
    await page.evaluate(() =>
      (window as any).__gate("update_pronunciation_rule"),
    );
    await page.getByRole("button", { name: "Save" }).click();

    await row(page, "fazer.ai").getByRole("button", { name: "Edit" }).click();
    await replacementInput(page).fill("fazer ponto a i");
    await page.evaluate(() =>
      (window as any).__open("update_pronunciation_rule"),
    );

    await expect(row(page, "GitHub")).toContainText("guít-râb");
    await expect(termInput(page)).toHaveValue("fazer.ai");
    await expect(replacementInput(page)).toHaveValue("fazer ponto a i");
  });

  test("the switch only sends the enabled flag, after pending edits", async ({
    page,
  }) => {
    await openPronunciation(page);
    await row(page, "GitHub").getByRole("button", { name: "Edit" }).click();
    await replacementInput(page).fill("guít-râb");
    await page.evaluate(() =>
      (window as any).__gate("update_pronunciation_rule"),
    );
    await page.getByRole("button", { name: "Save" }).click();
    await row(page, "GitHub")
      .getByLabel("Turn rule on or off")
      .click({ force: true });
    await page.evaluate(() =>
      (window as any).__open("update_pronunciation_rule"),
    );

    await expect(row(page, "GitHub")).toContainText("guít-râb");
    const calls = (await invokeCalls(page)).filter((c) =>
      ["update_pronunciation_rule", "set_pronunciation_rule_enabled"].includes(
        c.cmd,
      ),
    );
    expect(calls.map((c) => c.cmd)).toEqual([
      "update_pronunciation_rule",
      "set_pronunciation_rule_enabled",
    ]);
    expect(calls[1].args).toEqual({ id: "a", enabled: false });
    expect(calls[0].args).not.toHaveProperty("input.enabled");
  });

  test("the screen works without Intl.Segmenter (WebKit before Safari 14.1)", async ({
    page,
  }) => {
    await page.addInitScript(() => {
      delete (Intl as any).Segmenter;
    });
    await openPronunciation(page);
    await termInput(page).fill("a    b");
    await expect(
      page.getByText("There is already a rule for this word."),
    ).toBeVisible();
  });

  test("only the newest duplicate check counts", async ({ page }) => {
    await openPronunciation(page);
    await page.evaluate(() => ((window as any).__holdChecks = true));
    await termInput(page).fill("a b");
    await page.waitForFunction(() => (window as any).__heldChecks.length >= 1);
    await termInput(page).fill("a b c");
    await page.waitForFunction(() => (window as any).__heldChecks.length >= 2);
    // The newer check ("a b c": free) answers first, the older one ("a b":
    // taken) last.
    const held = await page.evaluate(() => (window as any).__heldChecks.length);
    await page.evaluate(
      (last) => (window as any).__answerCheck(last),
      held - 1,
    );
    for (let i = 0; i < held - 1; i++)
      await page.evaluate((i) => (window as any).__answerCheck(i), i);
    await page.waitForTimeout(100);
    await expect(
      page.getByText("There is already a rule for this word."),
    ).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Add" })).toBeEnabled();
  });

  test("whitespace-padded terms count as duplicates", async ({ page }) => {
    await openPronunciation(page);
    await termInput(page).fill("a    b");
    await expect(
      page.getByText("There is already a rule for this word."),
    ).toBeVisible();
    await expect(page.getByRole("button", { name: "Add" })).toBeDisabled();
  });
});

test.describe("English passages", () => {
  test("the setting shows its default and saves the chosen mode", async ({
    page,
  }) => {
    await mockPronunciation(page);
    await openPronunciation(page);
    const setting = page.getByTestId("foreign-text-mode");
    await expect(setting).toContainText("English passages");
    await expect(setting.getByRole("button").first()).toHaveText(
      "English voice",
    );
    await setting.getByRole("button").first().click();
    await setting.getByRole("button", { name: "Same voice" }).click();
    await expect
      .poll(async () =>
        (await invokeCalls(page)).filter(
          (c) => c.cmd === "change_foreign_text_mode_setting",
        ),
      )
      .toEqual([
        {
          cmd: "change_foreign_text_mode_setting",
          args: { mode: "same_voice" },
        },
      ]);
  });
});
