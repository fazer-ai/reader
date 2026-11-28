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
 * Returns a predicate that accepts an event only if it is not older than
 * the newest one accepted so far. Events can arrive out of order: a load
 * descheduled before announcing itself can emit `loading_started` after a
 * newer selection already loaded, which would leave the selector on
 * Loading.
 */
export function createModelStateFilter(): (event: ModelStateEvent) => boolean {
  let newest = -1;
  return (event) => {
    if (typeof event.generation !== "number") return true;
    if (event.generation < newest) return false;
    newest = event.generation;
    return true;
  };
}
