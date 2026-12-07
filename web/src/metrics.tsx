import type { ComponentChildren } from "preact";
import type {
  GpuDeviceMetrics,
  HostMetrics,
  MetricAvailability,
  PeerStatus,
} from "./api";
import { expired, timestampMs } from "./freshness";
import { validMemory, validPercent, type HistorySample } from "./history";
import { resourceChart } from "./chart";
import { Icon, type IconName } from "./ui";

const MIB = 1024 ** 2,
  GIB = 1024 ** 3;
export function formatBytes(bytes: number): string {
  return bytes >= GIB
    ? `${(bytes / GIB).toFixed(1)} GiB`
    : `${(bytes / MIB).toFixed(1)} MiB`;
}
export function formatSampledAt(ts: number | null | undefined): string {
  if (ts == null || !Number.isFinite(ts)) return "not sampled yet";
  return new Date(ts > 1e12 ? ts : ts * 1000).toLocaleTimeString();
}
function availabilityLabel(status: MetricAvailability) {
  return status === "unsupported" ? "Unsupported" : "Unavailable";
}
function ratio(used: number, total: number) {
  return `${((used / total) * 100).toFixed(1)}%`;
}

/** Read-only numeric semantics accompany the visible history, never synthetic values. */
function renderMeter(
  label: string,
  percent: number,
  memory: boolean,
  stale: boolean,
) {
  return (
    <span
      class={`usage-meter${memory ? " usage-meter-memory" : ""}`}
      role="meter"
      aria-label={`${label}${stale ? " (cached, stale)" : " (latest sample)"}`}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent}
      aria-valuetext={`${percent.toFixed(1)}% ${memory ? "used" : "busy"}${stale ? ", stale cached sample" : ""}`}
    >
      <span class="usage-meter-fill" style={{ width: `${percent}%` }} />
    </span>
  );
}
function unavailable(status: MetricAvailability, error?: string | null) {
  return (
    <span class="metric-unavailable">
      {availabilityLabel(status)}
      {error ? <span class="metric-error"> — {error}</span> : ""}
    </span>
  );
}

/** Pure component function also makes the measured-value/empty-state contract directly testable. */
export function MetricCard({
  title,
  icon,
  value,
  detail,
  chart,
  meter,
  memory = false,
}: {
  title: string;
  icon: IconName;
  value: ComponentChildren;
  detail?: ComponentChildren;
  chart: ComponentChildren;
  meter?: ComponentChildren;
  memory?: boolean;
}) {
  return (
    <div class={`metric-card${memory ? " metric-memory" : ""}`}>
      <div class="metric-heading">
        <h4>
          <Icon name={icon} />
          {title}
        </h4>
        <span class="metric-kind">
          {memory ? "Memory used" : "Compute busy"}
        </span>
      </div>
      <div class="metric-reading">
        <span class="metric-value">{value}</span>
        {detail && <span class="metric-detail">{detail}</span>}
        {meter}
      </div>
      {chart}
    </div>
  );
}
function gpuItem(
  gpu: GpuDeviceMetrics,
  sectionStatus: MetricAvailability,
  stale: boolean,
  samples: HistorySample[],
  now: number,
) {
  const available = sectionStatus === "available" && gpu.status === "available";
  const util = available && validPercent(gpu.utilization_percent);
  const vram =
    available && validMemory(gpu.vram_used_bytes, gpu.vram_total_bytes);
  return (
    <li key={gpu.uuid} class="gpu-item">
      <div class="gpu-title">
        <strong>
          <Icon name="gpu" />
          GPU {gpu.index}: {gpu.name}
        </strong>
        <span class="subtle-label">NVIDIA</span>
      </div>
      <div class="gpu-stats">
        {MetricCard({
          title: "Utilization",
          icon: "activity",
          value: util ? `${gpu.utilization_percent}%` : unavailable(gpu.status),
          meter:
            util &&
            renderMeter(
              `GPU ${gpu.index} (${gpu.uuid}) utilization`,
              gpu.utilization_percent!,
              false,
              stale,
            ),
          chart: resourceChart(
            `GPU ${gpu.index} (${gpu.uuid}) utilization`,
            samples,
            (sample) => sample.gpus[gpu.uuid]?.utilization ?? null,
            now,
          ),
        })}
        {MetricCard({
          title: "VRAM",
          icon: "memory",
          memory: true,
          value: vram
            ? ratio(gpu.vram_used_bytes!, gpu.vram_total_bytes!)
            : unavailable(gpu.status),
          detail: vram
            ? `${formatBytes(gpu.vram_used_bytes!)} / ${formatBytes(gpu.vram_total_bytes!)} used`
            : undefined,
          meter:
            vram &&
            renderMeter(
              `GPU ${gpu.index} (${gpu.uuid}) VRAM`,
              (100 * gpu.vram_used_bytes!) / gpu.vram_total_bytes!,
              true,
              stale,
            ),
          chart: resourceChart(
            `GPU ${gpu.index} (${gpu.uuid}) VRAM`,
            samples,
            (sample) => sample.gpus[gpu.uuid]?.memory ?? null,
            now,
            formatBytes,
          ),
        })}
      </div>
      {gpu.error && <p class="metric-unavailable gpu-error">{gpu.error}</p>}
    </li>
  );
}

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
  const isStale =
    stale || nodeStatus !== "online" || expired(metrics?.sampled_at, now);
  const sampled = timestampMs(metrics?.sampled_at);
  const sampleAge =
    sampled === undefined
      ? undefined
      : Math.max(0, Math.floor((now - sampled) / 1000));
  const cpu =
    metrics?.cpu.status === "available" &&
    validPercent(metrics.cpu.usage_percent);
  const ram =
    metrics?.memory.status === "available" &&
    validMemory(metrics.memory.used_bytes, metrics.memory.total_bytes);
  return (
    <section
      class={`metrics-panel panel${isStale ? " metrics-stale" : ""}`}
      aria-label="Host resources"
    >
      <header class="metrics-header panel-header">
        <h3 class="panel-title">
          <Icon name="cpu" />
          Host resources
          <span class="sr-only"> — all processes on this node</span>
        </h3>
        <span
          class="sample-age"
          title={`Sampled: ${formatSampledAt(metrics?.sampled_at)}; 30s freshness deadline`}
        >
          {sampleAge === undefined
            ? "Not sampled yet"
            : `${isStale ? "Cached" : "Sampled"} ${sampleAge}s ago`}
        </span>
      </header>
      <div class="metrics-toolbar">
        <span title="Timestamped samples collected in this browser; no persistent history">
          60s history
        </span>
        <span class="metrics-legend">
          <span class="legend-key compute-key">Compute</span>
          <span class="legend-key memory-key">Memory</span>
        </span>
      </div>
      {isStale && (
        <p class="metrics-stale-note">
          <span class="badge badge-stale">STALE</span>
          <span>
            {sampleAge === undefined
              ? `No verified resource sample yet (${nodeStatus}).`
              : `Cached metrics — not current (${nodeStatus}). Values retained; gaps are not zero.`}
          </span>
        </p>
      )}
      {!metrics ? (
        <p class="metric-unavailable metrics-empty">Metrics unavailable</p>
      ) : (
        <>
          <div class="metrics-grid">
            {MetricCard({
              title: "CPU",
              icon: "cpu",
              value: cpu
                ? `${metrics.cpu.usage_percent!.toFixed(1)}%`
                : unavailable(metrics.cpu.status, metrics.cpu.error),
              meter:
                cpu &&
                renderMeter(
                  "CPU utilization",
                  metrics.cpu.usage_percent!,
                  false,
                  isStale,
                ),
              chart: resourceChart(
                "CPU utilization",
                samples,
                (sample) => sample.cpu,
                now,
              ),
            })}
            {MetricCard({
              title: "RAM",
              icon: "memory",
              memory: true,
              value: ram
                ? ratio(metrics.memory.used_bytes!, metrics.memory.total_bytes!)
                : unavailable(metrics.memory.status, metrics.memory.error),
              detail: ram
                ? `${formatBytes(metrics.memory.used_bytes!)} / ${formatBytes(metrics.memory.total_bytes!)} used`
                : undefined,
              meter:
                ram &&
                renderMeter(
                  "RAM",
                  (100 * metrics.memory.used_bytes!) /
                    metrics.memory.total_bytes!,
                  true,
                  isStale,
                ),
              chart: resourceChart(
                "RAM",
                samples,
                (sample) => sample.ram,
                now,
                formatBytes,
              ),
            })}
          </div>
          <div class="metric-card-gpus">
            {metrics.gpus.status !== "available" ? (
              <div class="gpu-unavailable">
                <Icon name="gpu" />
                <div>
                  <strong>GPU telemetry</strong>
                  <p>{unavailable(metrics.gpus.status, metrics.gpus.error)}</p>
                </div>
              </div>
            ) : !metrics.gpus.devices.length ? (
              <p class="hint gpu-unavailable">No NVIDIA GPUs detected</p>
            ) : (
              <ul class="gpu-list">
                {metrics.gpus.devices.map((gpu) =>
                  gpuItem(gpu, metrics.gpus.status, isStale, samples, now),
                )}
              </ul>
            )}
          </div>
        </>
      )}
      {metrics && (
        <details class="resource-details">
          <summary>Resource details</summary>
          <p>
            Sampled: {formatSampledAt(metrics.sampled_at)} · Collector:{" "}
            {metrics.status}
          </p>
          <p>
            CPU: {metrics.cpu.logical_cores ?? "unknown"} logical cores ·
            host-wide, all processes
          </p>
          {metrics.gpus.devices.map((gpu) => (
            <p key={gpu.uuid}>
              GPU {gpu.index}: {gpu.name} · UUID {gpu.uuid}
            </p>
          ))}
        </details>
      )}
    </section>
  );
}
