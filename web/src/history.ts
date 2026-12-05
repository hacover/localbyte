import type { HostMetrics } from './api';
import { expired, targetStale, timestampMs, type DashboardState } from './freshness';

export const HISTORY_MS = 60_000;
export const MAX_SAMPLES = 128;
// The independent read poll is 10s. Missing a poll must not draw a continuous line.
export const MAX_JOIN_MS = 15_000;
export interface MemorySample { used: number; total: number }
export interface ResourceSample { utilization: number | null; memory: MemorySample | null }
export interface HistorySample {
  at: number;
  breakBefore: boolean;
  cpu: number | null;
  ram: MemorySample | null;
  gpus: Record<string, ResourceSample>;
}
export interface NodeHistory { samples: HistorySample[]; lastAt?: number; bootId?: string; interrupted: boolean }
export function validPercent(value: number | null): value is number {
  return value !== null && Number.isFinite(value) && value >= 0 && value <= 100;
}
export function validMemory(used: number | null, total: number | null): boolean {
  return used !== null && total !== null && Number.isFinite(used) && Number.isFinite(total) && used >= 0 && total > 0 && used <= total;
}
function memory(used: number | null, total: number | null): MemorySample | null {
  return validMemory(used, total) ? { used: used!, total: total! } : null;
}
function sample(metrics: HostMetrics, at: number, breakBefore: boolean): HistorySample {
  return {
    at, breakBefore,
    cpu: metrics.cpu.status === 'available' && validPercent(metrics.cpu.usage_percent) ? metrics.cpu.usage_percent : null,
    ram: metrics.memory.status === 'available' ? memory(metrics.memory.used_bytes, metrics.memory.total_bytes) : null,
    gpus: Object.fromEntries(metrics.gpus.devices.filter(g => g.uuid).map(g => [g.uuid, {
      utilization: metrics.gpus.status === 'available' && g.status === 'available' && validPercent(g.utilization_percent) ? g.utilization_percent : null,
      memory: metrics.gpus.status === 'available' && g.status === 'available' ? memory(g.vram_used_bytes, g.vram_total_bytes) : null,
    }])),
  };
}

/** Page-local only. Observe the entire read store, never just the selected component.
 * No resampling: only a strictly newer, verified server sampled_at creates a point.
 */
export class MetricHistory {
  readonly nodes = new Map<string, NodeHistory>();
  private lastNow?: number;
  observe(state: DashboardState, now: number): void {
    // Browser clock rollback invalidates the window's time basis. Start over conservatively.
    if (this.lastNow !== undefined && now < this.lastNow) this.nodes.clear();
    this.lastNow = now;
    const ids = new Set(state.inventory?.nodes.map(n => n.node_id));
    for (const id of this.nodes.keys()) if (!ids.has(id)) this.nodes.delete(id);
    for (const id of ids) {
      const snapshot = state.snapshots[id]?.snapshot;
      let history = this.nodes.get(id);
      if (!history || (snapshot?.boot_id && history.bootId && snapshot.boot_id !== history.bootId)) {
        history = { samples: [], interrupted: true, bootId: snapshot?.boot_id };
        this.nodes.set(id, history);
      }
      if (snapshot?.boot_id) history.bootId = snapshot.boot_id;
      history.samples = history.samples.filter(s => s.at >= now - HISTORY_MS).slice(-MAX_SAMPLES);
      const metrics = snapshot?.metrics;
      const at = timestampMs(metrics?.sampled_at);
      if (targetStale(state, id, now) || !metrics || metrics.status !== 'available' || expired(metrics.sampled_at, now) || at === undefined || at > now) {
        history.interrupted = true;
        continue;
      }
      // A repeated snapshot is not a measurement; regressed clocks wait for catch-up
      // (or a new boot_id), rather than silently mixing two server time epochs.
      if (history.lastAt !== undefined && at <= history.lastAt) {
        const current = sample(metrics, at, false);
        const previous = history.samples.at(-1);
        // Availability may change even in a cached timestamp. It is not a new
        // measurement, but conservatively interrupts continuity on recovery.
        if (at < history.lastAt || (previous && (
            (previous.cpu !== null && current.cpu === null) || (previous.ram !== null && current.ram === null) ||
            Object.entries(previous.gpus).some(([uuid, gpu]) => !current.gpus[uuid] ||
              (gpu.utilization !== null && current.gpus[uuid].utilization === null) ||
              (gpu.memory !== null && current.gpus[uuid].memory === null))))) history.interrupted = true;
        continue;
      }
      history.samples.push(sample(metrics, at, history.interrupted));
      history.samples = history.samples.slice(-MAX_SAMPLES);
      history.lastAt = at;
      history.interrupted = false;
    }
  }
}

export interface ChartPoint { at: number; value: number; total?: number }
/** Null/unavailable frames, changed capacity and missing polls all break paths. */
export function chartSegments(samples: HistorySample[], select: (s: HistorySample) => number | MemorySample | null, now: number): ChartPoint[][] {
  const segments: ChartPoint[][] = [];
  let segment: ChartPoint[] = [];
  for (const s of samples) {
    if (s.at < now - HISTORY_MS || s.at > now) continue;
    const value = select(s);
    if (value === null) { segment = []; continue; }
    const point: ChartPoint = typeof value === 'number' ? { at: s.at, value } : { at: s.at, value: value.used, total: value.total };
    const previous = segment.at(-1);
    if (!previous || s.breakBefore || s.at - previous.at > MAX_JOIN_MS || point.total !== previous.total) {
      segment = [];
      segments.push(segment);
    }
    segment.push(point);
  }
  return segments;
}
