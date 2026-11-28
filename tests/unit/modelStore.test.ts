import { describe, expect, test } from "bun:test";

// A fake Tauri IPC: get_current_model and set_active_model answer when the
// test says so, with a model and the backend's selection revision.
type Selection = { model_id: string; revision: number };
const reads: ((s: Selection) => void)[] = [];
const selections: ((s: Selection) => void)[] = [];
(globalThis as any).window = {
  __TAURI_INTERNALS__: {
    invoke: async (cmd: string) => {
      if (cmd === "get_current_model")
        return new Promise<Selection>((resolve) => reads.push(resolve));
      if (cmd === "set_active_model")
        return new Promise<Selection>((resolve) => selections.push(resolve));
      throw new Error(`unexpected command ${cmd}`);
    },
  },
};

const { useModelStore } = await import("../../src/stores/modelStore");

const flush = () => new Promise((r) => setTimeout(r, 0));
const current = () => useModelStore.getState().currentModel;

describe("current model", () => {
  test("an older read answering last does not undo a newer one", async () => {
    const store = useModelStore.getState();
    const first = store.loadCurrentModel();
    const second = store.loadCurrentModel();
    await flush();
    reads.splice(1, 1)[0]({ model_id: "b", revision: 2 });
    await second;
    reads.splice(0, 1)[0]({ model_id: "a", revision: 1 });
    await first;
    expect(current()).toBe("b");
  });

  test("a late selection reply does not hide a newer read", async () => {
    const store = useModelStore.getState();
    // Select C, then D.
    const selectC = store.selectModel("c");
    const selectD = store.selectModel("d");
    await flush();
    selections.splice(1, 1)[0]({ model_id: "d", revision: 4 });
    expect(await selectD).toBe(true);
    // D loaded: its event starts a read, and C's reply lands before it.
    const read = store.loadCurrentModel();
    await flush();
    selections.splice(0, 1)[0]({ model_id: "c", revision: 3 });
    expect(await selectC).toBe(true);
    reads.splice(0, 1)[0]({ model_id: "d", revision: 4 });
    await read;
    expect(current()).toBe("d");
  });

  test("a read begun before a selection does not undo it", async () => {
    const store = useModelStore.getState();
    const read = store.loadCurrentModel();
    await flush();
    const select = store.selectModel("e");
    await flush();
    selections.splice(0, 1)[0]({ model_id: "e", revision: 5 });
    expect(await select).toBe(true);
    reads.splice(0, 1)[0]({ model_id: "d", revision: 4 });
    await read;
    expect(current()).toBe("e");
  });
});
