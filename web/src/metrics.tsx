import type {
  GpuDeviceMetrics,
  HostMetrics,
  MetricAvailability,
  PeerStatus,
} from './api';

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

function renderUnavailable(status: MetricAvailability, error?: string | null) {
  return (
    <p class="metric-unavailable">
      {availabilityLabel(status)}
      {error ? ` — ${error}` : ''}
    </p>
  );
}

function renderGpuItem(gpu: GpuDeviceMetrics) {
  const utilValid = gpu.utilization_percent !== null;
  const utilText = utilValid ? `${gpu.utilization_percent}%` : availabilityLabel(gpu.status);
  const vramValid =
    gpu.vram_used_bytes !== null &&
    gpu.vram_total_bytes !== null &&
    gpu.vram_total_bytes > 0;
  const vramText = vramValid
    ? `${formatBytes(gpu.vram_used_bytes!)} / ${formatBytes(gpu.vram_total_bytes!)} (${formatRatioPercent(gpu.vram_used_bytes!, gpu.vram_total_bytes!)})`
    : availabilityLabel(gpu.status);

  return (
    <li key={gpu.uuid} class="gpu-item">
      <div class="gpu-title">
        <strong>
          GPU {gpu.index}: {gpu.name}
        </strong>
        <span class="node-meta">UUID: {gpu.uuid}</span>
      </div>
      <div class="gpu-stats">
        <span>
          Utilization:{' '}
          <span class={utilValid ? undefined : 'metric-unavailable'}>
            {utilText}
          </span>
        </span>
        <span>
          VRAM:{' '}
          <span class={vramValid ? undefined : 'metric-unavailable'}>{vramText}</span>
        </span>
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
}: {
  metrics?: HostMetrics | null;
  stale: boolean;
  nodeStatus: PeerStatus;
}) {
  const isStale = stale || nodeStatus !== 'online';

  return (
    <section class={`metrics-panel${isStale ? ' metrics-stale' : ''}`}>
      <header class="metrics-header">
        <div>
          <h3>Workstation metrics</h3>
          <p class="node-meta">Sampled: {formatSampledAt(metrics?.sampled_at)}</p>
        </div>
        {isStale && (
          <div class="badge-group">
            <span class="badge badge-stale">STALE</span>
            <span class="hint">Cached metrics ({nodeStatus})</span>
          </div>
        )}
      </header>

      {!metrics ? (
        <p class="metric-unavailable">Metrics unavailable</p>
      ) : (
        <div class="metrics-grid">
          <div class="metric-card">
            <h4>CPU</h4>
            {metrics.cpu.status === 'available' && metrics.cpu.usage_percent !== null ? (
              <p>
                <span class="metric-value">{metrics.cpu.usage_percent.toFixed(1)}%</span>
                {metrics.cpu.logical_cores !== null &&
                  <span class="metric-detail">{metrics.cpu.logical_cores} logical cores</span>}
              </p>
            ) : (
              renderUnavailable(metrics.cpu.status, metrics.cpu.error)
            )}
          </div>

          <div class="metric-card">
            <h4>RAM</h4>
            {metrics.memory.status === 'available' &&
            metrics.memory.used_bytes !== null &&
            metrics.memory.total_bytes !== null &&
            metrics.memory.total_bytes > 0 ? (
              <p>
                <span class="metric-value">{formatRatioPercent(metrics.memory.used_bytes, metrics.memory.total_bytes)}</span>
                <span class="metric-detail">{formatBytes(metrics.memory.used_bytes)} / {formatBytes(metrics.memory.total_bytes)} used</span>
              </p>
            ) : (
              renderUnavailable(metrics.memory.status, metrics.memory.error)
            )}
          </div>

          <div class="metric-card metric-card-gpus">
            <h4>GPUs</h4>
            {metrics.gpus.status !== 'available' ? (
              renderUnavailable(metrics.gpus.status, metrics.gpus.error)
            ) : metrics.gpus.devices.length === 0 ? (
              <p class="hint">No NVIDIA GPUs detected</p>
            ) : (
              <ul class="gpu-list">{metrics.gpus.devices.map(renderGpuItem)}</ul>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
