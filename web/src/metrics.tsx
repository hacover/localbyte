import type {
  GpuDeviceMetrics,
  HostMetrics,
  MetricAvailability,
  PeerStatus,
} from './api';

import { expired, timestampMs } from './freshness';
import { validMemory, validPercent, type HistorySample } from './history';
import { resourceChart } from './chart';

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;

/** Format a byte count in GiB (>= 1 GiB) or MiB with one decimal place. */
export function formatBytes(bytes: number): string {
  if (bytes >= GIB) {
    return `${(bytes / GIB).toFixed(1)} GiB`;
  }
  return `${(bytes / MIB).toFixed(1)} MiB`;
}

/** Format a Unix timestamp (seconds or ms) as a local time string, or fallback text when absent. */
export function formatSampledAt(ts: number | null | undefined): string {
  if (ts === null || ts === undefined) return 'not sampled yet';
  const ms = ts > 1e12 ? ts : ts * 1000;
  return new Date(ms).toLocaleTimeString();
}

function availabilityLabel(status: MetricAvailability): string {
  return status === 'unsupported' ? 'Unsupported' : 'Unavailable';
}

function formatRatioPercent(used: number, total: number): string {
  return `${((used / total) * 100).toFixed(1)}%`;
}

/** A fixed-scale, read-only meter. No animation or invented samples between updates. */
function renderMeter(label: string, percent: number, memory: boolean, stale: boolean) {
  return (
    <span
      class={`usage-meter${memory ? ' usage-meter-memory' : ''}`}
      role="meter"
      aria-label={`${label}${stale ? ' (cached, stale)' : ' (latest sample)'}`}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent}
      aria-valuetext={`${percent.toFixed(1)}% ${memory ? 'used' : 'busy'}${stale ? ', stale cached sample' : ''}`}
    >
      <span class="usage-meter-fill" style={{ width: `${percent}%` }} />
    </span>
  );
}

function renderUnavailable(status: MetricAvailability, error?: string | null) {
  return (
    <p class="metric-unavailable">
      {availabilityLabel(status)}
      {error ? ` — ${error}` : ''}
    </p>
  );
}

function renderGpuItem(gpu: GpuDeviceMetrics, stale: boolean, samples: HistorySample[], now: number) {
  const utilValid = gpu.status === 'available' && validPercent(gpu.utilization_percent);
  const utilText = utilValid ? `${gpu.utilization_percent}%` : availabilityLabel(gpu.status);
  const vramValid = gpu.status === 'available' &&
    validMemory(gpu.vram_used_bytes, gpu.vram_total_bytes);
  const vramText = vramValid
    ? `${formatBytes(gpu.vram_used_bytes!)} / ${formatBytes(gpu.vram_total_bytes!)} (${formatRatioPercent(gpu.vram_used_bytes!, gpu.vram_total_bytes!)})`
    : availabilityLabel(gpu.status);

  return (
    <li key={gpu.uuid} class="gpu-item">
      <div class="gpu-title">
        <strong>
          GPU {gpu.index}: {gpu.name}
        </strong>

      </div>
      <div class="gpu-stats">
        <div>
          <span>Utilization: </span>
          <span class={utilValid ? undefined : 'metric-unavailable'}>{utilText}</span>
          {utilValid && renderMeter(`GPU ${gpu.index} (${gpu.uuid}) utilization`, gpu.utilization_percent!, false, stale)}
          {resourceChart(`GPU ${gpu.index} (${gpu.uuid}) utilization`, samples, s => s.gpus[gpu.uuid]?.utilization ?? null, now)}
        </div>
        <div>
          <span>VRAM: </span>
          <span class={vramValid ? undefined : 'metric-unavailable'}>{vramText}</span>
          {vramValid && renderMeter(`GPU ${gpu.index} (${gpu.uuid}) VRAM`, 100 * gpu.vram_used_bytes! / gpu.vram_total_bytes!, true, stale)}
          {resourceChart(`GPU ${gpu.index} (${gpu.uuid}) VRAM`, samples, s => s.gpus[gpu.uuid]?.memory ?? null, now, formatBytes)}
        </div>
      </div>
      {gpu.error && <p class="metric-unavailable">{gpu.error}</p>}
    </li>
  );
}

/** Render per-node CPU, RAM, and NVIDIA GPU telemetry with explicit unavailable/stale states. */
export function MetricsPanel({
  metrics,
  stale,
  nodeStatus,
  now = Date.now(),
  samples = [],
}: {
  metrics?: HostMetrics | null;
  stale: boolean;
  nodeStatus: PeerStatus;
  now?: number;
  samples?: HistorySample[];
}) {
  const isStale = stale || nodeStatus !== 'online' || expired(metrics?.sampled_at, now);

  return (
    <section class={`metrics-panel${isStale ? ' metrics-stale' : ''}`}>
      <header class="metrics-header">
        <div>
          <h3>Host resources — all processes on this node</h3>
          <p class="node-meta">Sampled: {formatSampledAt(metrics?.sampled_at)}
            {timestampMs(metrics?.sampled_at) !== undefined && ` (${Math.max(0, Math.floor((now - timestampMs(metrics?.sampled_at)!) / 1000))}s ago; 30s deadline)`}
          </p>
        </div>
        {isStale && (
          <div class="badge-group">
            <span class="badge badge-stale">STALE</span>
            <span class="hint">Cached metrics — not current ({nodeStatus}); retained values, not a new sample</span>
          </div>
        )}
      </header>

      {metrics && (
        <p class="metrics-legend">
          <span class="metrics-legend-keys">
            <span><i class="legend-swatch" aria-hidden="true" />Compute busy</span>
            <span><i class="legend-swatch legend-swatch-memory" aria-hidden="true" />Memory used</span>
          </span>
        </p>
      )}

      {!metrics ? (
        <p class="metric-unavailable">Metrics unavailable</p>
      ) : (
        <div class="metrics-grid">
          <div class="metric-card">
            <h4>CPU</h4>
            {metrics.cpu.status === 'available' && validPercent(metrics.cpu.usage_percent) ? (
              <p>
                <span class="metric-value">{metrics.cpu.usage_percent.toFixed(1)}%</span>
                {renderMeter('CPU utilization', metrics.cpu.usage_percent, false, isStale)}

              </p>
            ) : (
              renderUnavailable(metrics.cpu.status, metrics.cpu.error)
            )}
            {resourceChart('CPU utilization', samples, s => s.cpu, now)}
          </div>

          <div class="metric-card">
            <h4>RAM</h4>
            {metrics.memory.status === 'available' &&
            validMemory(metrics.memory.used_bytes, metrics.memory.total_bytes) ? (
              <p>
                <span class="metric-value">{formatRatioPercent(metrics.memory.used_bytes!, metrics.memory.total_bytes!)}</span>
                {renderMeter('RAM', 100 * metrics.memory.used_bytes! / metrics.memory.total_bytes!, true, isStale)}
                <span class="metric-detail">{formatBytes(metrics.memory.used_bytes!)} / {formatBytes(metrics.memory.total_bytes!)} used</span>
              </p>
            ) : (
              renderUnavailable(metrics.memory.status, metrics.memory.error)
            )}
            {resourceChart('RAM', samples, s => s.ram, now, formatBytes)}
          </div>

          <div class="metric-card metric-card-gpus">
            <h4>GPUs</h4>
            {metrics.gpus.status !== 'available' ? (
              renderUnavailable(metrics.gpus.status, metrics.gpus.error)
            ) : metrics.gpus.devices.length === 0 ? (
              <p class="hint">No NVIDIA GPUs detected</p>
            ) : (
              <ul class="gpu-list">{metrics.gpus.devices.map(gpu => renderGpuItem(gpu, isStale, samples, now))}</ul>
            )}
          </div>
        </div>
      )}
      {metrics && <details class="resource-details"><summary>Resource details</summary>
        <p>Collector: {metrics.status} · CPU: {metrics.cpu.logical_cores ?? 'unknown'} logical cores</p>
        {metrics.gpus.devices.map(gpu => <p key={gpu.uuid}>GPU {gpu.index}: {gpu.name} · UUID {gpu.uuid}</p>)}
      </details>}
    </section>
  );
}
