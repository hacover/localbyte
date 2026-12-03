import type { SseEvent } from './api';

export interface EventHandlers {
  onResync: () => void | Promise<void>;
  onConnection?: (connected: boolean) => void;
}

const INVALIDATION_EVENTS = [
  'snapshot_changed',
  'operation_changed',
  'peer_changed',
  'metrics_changed',
  'resync_required',
] as const;

/** Subscribe to daemon SSE invalidations using subscribe-then-fetch with coalesced resyncs. */
export function subscribeEvents(
  url: string,
  handlers: EventHandlers,
  EventSourceImpl: typeof EventSource = globalThis.EventSource,
): () => void {
  const source = new EventSourceImpl(url);
  let closed = false;
  let inFlight = false;
  let pending = false;
  let needsResyncOnOpen = false;
  let lastBootId: string | null = null;
  let lastRevision: number | null = null;

  const scheduleResync = () => {
    if (closed) return;
    if (inFlight) {
      pending = true;
      return;
    }
    inFlight = true;
    void (async () => {
      try {
        do {
          pending = false;
          if (closed) break;
          try {
            await handlers.onResync();
          } catch {
            // Caller handles resync errors; keep loop alive for follow-up invalidations.
          }
        } while (pending && !closed);
      } finally {
        inFlight = false;
      }
    })();
  };

  const handleInvalidation = (eventName: string, rawData: string) => {
    if (closed) return;
    try {
      const parsed = JSON.parse(rawData) as Partial<SseEvent>;
      const bootId = typeof parsed.boot_id === 'string' ? parsed.boot_id : null;
      const revision = typeof parsed.revision === 'number' ? parsed.revision : null;
      const bootChanged = bootId !== null && lastBootId !== null && bootId !== lastBootId;
      const hasGap =
        !bootChanged &&
        bootId !== null &&
        revision !== null &&
        lastRevision !== null &&
        revision > lastRevision + 1;
      if (bootId !== null) {
        lastBootId = bootId;
      }
      if (revision !== null && (bootChanged || lastRevision === null || revision > lastRevision)) {
        lastRevision = revision;
      }
      if (bootChanged || hasGap || eventName === 'resync_required') {
        scheduleResync();
        return;
      }
    } catch {
      // Malformed event payload still triggers an authoritative resync.
    }
    scheduleResync();
  };

  source.addEventListener('open', () => {
    if (closed) return;
    handlers.onConnection?.(true);
    if (needsResyncOnOpen) {
      needsResyncOnOpen = false;
      scheduleResync();
    }
  });

  source.addEventListener('error', () => {
    if (closed) return;
    needsResyncOnOpen = true;
    handlers.onConnection?.(false);
  });

  for (const eventName of INVALIDATION_EVENTS) {
    source.addEventListener(eventName, event => {
      const data = 'data' in event && typeof event.data === 'string' ? event.data : '{}';
      handleInvalidation(eventName, data);
    });
  }

  // Subscribe-then-fetch: listeners are attached before kicking off the initial resync.
  scheduleResync();

  return () => {
    closed = true;
    pending = false;
    source.close();
  };
}
