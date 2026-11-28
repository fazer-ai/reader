/** Payload of the backend's `model-state-changed` event. */
export interface ModelStateEvent {
  event_type: string;
  model_id?: string | null;
  model_name?: string | null;
  error?: string | null;
  /** Engine slot generation the event belongs to. */
  generation: number;
  /**
   * Load attempt the event belongs to, increasing across the app's life. A
   * retry after a failed load keeps the generation and takes a new
   * attempt. 0 for events of no load (`unloaded` by a switch or unload).
   */
  attempt?: number;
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
 * the newest one accepted so far, by generation, then by load attempt
 * within the generation, then by phase within the attempt. Events can
 * arrive out of order: a load descheduled before announcing itself can
 * emit `loading_started` after a newer selection already loaded (the
 * selector would stay on Loading), and a switch can emit its `unloaded`
 * after its own load finished (the selector would show the loaded model as
 * unloaded). A retry after a failed load keeps the generation, and its new
 * attempt lets its `loading_started` through.
 */
export function createModelStateFilter(): (event: ModelStateEvent) => boolean {
  // Newest accepted (generation, attempt, phase), compared in that order.
  let newest: [number, number, number] = [-1, -1, -1];
  return (event) => {
    if (typeof event.generation !== "number") return true;
    const eventPhase = phase(event.event_type);
    // Accepted without moving the order: it says nothing about the load.
    if (eventPhase === null) return true;
    const key: [number, number, number] = [
      event.generation,
      event.attempt ?? 0,
      eventPhase,
    ];
    for (let i = 0; i < key.length; i++) {
      if (key[i] < newest[i]) return false;
      if (key[i] > newest[i]) break;
    }
    newest = key;
    return true;
  };
}
