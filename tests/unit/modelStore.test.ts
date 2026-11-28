import { describe, expect, test } from "bun:test";

// A fake Tauri IPC: get_current_model answers when the test says so.
const pending: ((model: string) => void)[] = [];
(globalThis as any).window = {
  __TAURI_INTERNALS__: {
    invoke: async (cmd: string) => {
      if (cmd === "get_current_model")
        return new Promise<string>((resolve) => pending.push(resolve));
      if (cmd === "set_active_model") return null;
      throw new Error(`unexpected command ${cmd}`);
    },
  },
};

const { useModelStore } = await import("../../src/stores/modelStore");

const flush = () => new Promise((r) => setTimeout(r, 0));

describe("current model reads", () => {
  test("an older read answering last does not undo a newer one", async () => {
    const store = useModelStore.getState();
    const first = store.loadCurrentModel();
    const second = store.loadCurrentModel();
    await flush();
    pending.splice(1, 1)[0]("b");
    await second;
    pending.splice(0, 1)[0]("a");
    await first;
    expect(useModelStore.getState().currentModel).toBe("b");
  });

  test("a read begun before a selection does not undo it", async () => {
    const store = useModelStore.getState();
    const read = store.loadCurrentModel();
    await flush();
    expect(await store.selectModel("c")).toBe(true);
    pending.splice(0, 1)[0]("b");
    await read;
    expect(useModelStore.getState().currentModel).toBe("c");
  });
});
