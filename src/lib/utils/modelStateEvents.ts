/** Payload of the backend's `model-state-changed` event. */
export interface ModelStateEvent {
  event_type: string;
  model_id?: string | null;
  model_name?: string | null;
  error?: string | null;
  /** Engine slot generation the event belongs to. */
  generation: number;
}

/**
 * Order of the events within one generation: the mutation that created it
 * (switch, unload) emits `unloaded`, then its load emits `loading_started`
 * and finally `loaded` or `loading_failed`.
 */
function phase(eventType: string): number | null {
  switch (eventType) {
    case "unloaded":
      return 0;
    case "loading_started":
      return 1;
    case "loaded":
    case "loading_failed":
      return 2;
    default:
      // Not part of a load's lifecycle (e.g. `models_changed`).
      return null;
  }
}

/**
 * Returns a predicate that accepts an event only if it is not older than
 * the newest one accepted so far, by generation and then by phase within
 * the generation. Events can arrive out of order: a load descheduled
 * before announcing itself can emit `loading_started` after a newer
 * selection already loaded (the selector would stay on Loading), and a
 * switch can emit its `unloaded` after its own load finished (the
 * selector would show the loaded model as unloaded).
 */
export function createModelStateFilter(): (event: ModelStateEvent) => boolean {
  let newestGeneration = -1;
  let newestPhase = -1;
  return (event) => {
    if (typeof event.generation !== "number") return true;
    const eventPhase = phase(event.event_type);
    // Accepted without moving the order: it says nothing about the load.
    if (eventPhase === null) return true;
    if (
      event.generation < newestGeneration ||
      (event.generation === newestGeneration && eventPhase < newestPhase)
    ) {
      return false;
    }
    newestGeneration = event.generation;
    newestPhase = eventPhase;
    return true;
  };
}
