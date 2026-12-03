import { nodeSnapshotPath, request, type NodesResponse, type PeerSnapshotResponse } from './api';

// 10s independent read poll; 30s allows two missed polls. Backend metrics: 2s,
// peer probes: 3s (2s deadline). Transport activity never extends these deadlines.
export const READ_POLL_MS = 10_000;
export const FRESHNESS_MS = 30_000;
export const READ_TIMEOUT_MS = 8_000;

export function timestampMs(ts: number | null | undefined): number | undefined {
  return ts == null || !Number.isFinite(ts) ? undefined : ts > 1e12 ? ts : ts * 1000;
}

export function expired(ts: number | null | undefined, now: number): boolean {
  const ms = timestampMs(ts);
  // Missing or implausibly future timestamps cannot verify current data.
  return ms === undefined || ms > now + 5_000 || now - ms >= FRESHNESS_MS;
}

export interface ReadHealth {
  succeededAt?: number;
  error?: string;
}
export interface DashboardState {
  inventory?: NodesResponse;
  inventoryHealth: ReadHealth;
  snapshots: Record<string, PeerSnapshotResponse>;
  snapshotHealth: Record<string, ReadHealth>;
}

export function inventoryStale(state: DashboardState, now: number): boolean {
  return Boolean(state.inventoryHealth.error) || expired(state.inventoryHealth.succeededAt, now);
}

export function targetStale(state: DashboardState, nodeId: string, now: number): boolean {
  const node = state.inventory?.nodes.find(n => n.node_id === nodeId);
  const snap = state.snapshots[nodeId];
  const health = state.snapshotHealth[nodeId];
  return inventoryStale(state, now) || !node || node.stale || node.status !== 'online' ||
    !snap?.snapshot || snap.stale || snap.status !== 'online' || Boolean(health?.error) ||
    expired(health?.succeededAt, now) || expired(snap.snapshot.observed_at, now);
}

/** Read-only deadline, including body parsing. Never used for command requests. */
export async function readStatus<T>(path: string): Promise<T> {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout>;
  try {
    return await Promise.race([
      request<T>(path, false, (url, init) => fetch(url, { ...init, signal: controller.signal })),
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => {
          controller.abort();
          reject(new Error('Status read timed out (8s)'));
        }, READ_TIMEOUT_MS);
      }),
    ]);
  } finally {
    clearTimeout(timer!);
  }
}

/** Synchronous source of truth for both rendering and command admission. */
export class DashboardReads {
  state: DashboardState = { inventoryHealth: {}, snapshots: {}, snapshotHealth: {} };
  private sequence = 0;

  constructor(
    private changed: (state: DashboardState) => void,
    private read: <T>(path: string) => Promise<T> = readStatus,
    private now: () => number = Date.now,
  ) {}

  private publish(patch: Partial<DashboardState>) {
    this.state = { ...this.state, ...patch };
    this.changed(this.state);
  }

  async refresh(): Promise<void> {
    const seq = ++this.sequence;
    let inventory: NodesResponse;
    try {
      inventory = await this.read<NodesResponse>('/api/v1/nodes');
      if (seq !== this.sequence) return;
      this.publish({ inventory, inventoryHealth: { succeededAt: this.now() } });
    } catch (error) {
      if (seq === this.sequence) {
        this.publish({
          inventoryHealth: { ...this.state.inventoryHealth, error: String(error) },
          snapshotHealth: Object.fromEntries(Object.entries(this.state.snapshotHealth).map(
            ([id, health]) => [id, { ...health, error: 'Inventory failed; awaiting target refresh' }],
          )),
        });
      }
      return;
    }
    await Promise.all(inventory.nodes.map(async node => {
      const id = node.node_id;
      try {
        const snapshot = await this.read<PeerSnapshotResponse>(nodeSnapshotPath(id));
        if (seq !== this.sequence) return;
        const previous = this.state.snapshots[id];
        const previousTime = timestampMs(previous?.snapshot?.observed_at);
        const nextTime = timestampMs(snapshot.snapshot?.observed_at);
        // A delayed/cached response cannot replace a newer observation or reverify it.
        if (previousTime !== undefined && nextTime !== undefined && nextTime < previousTime) {
          throw new Error('Status response predates the last confirmed snapshot');
        }
        this.publish({
          snapshots: { ...this.state.snapshots, [id]: {
            ...snapshot,
            snapshot: snapshot.snapshot ?? previous?.snapshot ?? null,
          } },
          snapshotHealth: { ...this.state.snapshotHealth, [id]: snapshot.snapshot
            ? { succeededAt: this.now() }
            : { ...this.state.snapshotHealth[id], error: 'Snapshot unavailable; showing last confirmed data' },
          },
        });
      } catch (error) {
        if (seq !== this.sequence) return;
        this.publish({ snapshotHealth: {
          ...this.state.snapshotHealth,
          [id]: { ...this.state.snapshotHealth[id], error: String(error) },
        } });
      }
    }));
  }
}
