import { chartSegments, HISTORY_MS, type HistorySample, type MemorySample } from './history';

/** A static SVG: dots are measurements; straight lines only join adjacent verified samples. */
export function resourceChart(label: string, samples: HistorySample[], select: (s: HistorySample) => number | MemorySample | null, now: number, bytes?: (n: number) => string) {
  const segments = chartSegments(samples, select, now);
  const points = segments.flat();
  const max = bytes ? Math.max(1, ...points.map(p => p.total ?? p.value)) : 100;
  const x = (at: number) => 8 + 344 * (at - (now - HISTORY_MS)) / HISTORY_MS;
  const y = (value: number) => 98 - 88 * value / max;
  const coordinate = (p: { at: number; value: number }) => `${x(p.at).toFixed(2)},${y(p.value).toFixed(2)}`;
  const scale = bytes ? (points.length ? `${bytes(max)} capacity scale` : 'capacity not sampled') : '0–100% utilization';
  const description = `${label}, last 60 seconds, ${scale}. ${points.length} observed samples. Dots are measured values; gaps mean no verified measurement. ${bytes ? 'Line: used bytes. Total capacity is shown in the scale label; capacity changes break the line.' : ''}`;
  return <figure class={`resource-chart${bytes ? ' resource-chart-memory' : ''}`}>
    <div class="chart-scale" aria-hidden="true"><span>{bytes ? (points.length ? `0 – ${bytes(max)}` : 'Capacity not sampled') : '0–100%'}</span><span>{bytes ? 'Memory used' : 'Utilization'}</span></div>
    <svg viewBox="0 0 360 110" role="img" aria-label={description} preserveAspectRatio="none">
      <title>{label} — 60s recent history</title>
      <desc>{description}</desc>
      {[10, 32, 54, 76, 98].map(y => <line x1="8" x2="352" y1={y} y2={y} class="chart-grid" />)}
      {[8, 94, 180, 266, 352].map(x => <line x1={x} x2={x} y1="10" y2="98" class="chart-grid" />)}
      {segments.map(segment => <g>
        {segment.length > 1 && <>
          <path class="chart-area" d={`M${x(segment[0].at).toFixed(2)},98 L${segment.map(coordinate).join(' L')} L${x(segment[segment.length - 1].at).toFixed(2)},98 Z`} />
          <polyline class="chart-line" points={segment.map(coordinate).join(' ')} />
        </>}
        {segment.map(p => <g><circle class="chart-dot" cx={x(p.at)} cy={y(p.value)} r="2.3"><title>{new Date(p.at).toLocaleTimeString()}: {bytes ? bytes(p.value) + ' used / ' + bytes(p.total!) + ' total' : p.value.toFixed(1) + '%'}</title></circle></g>)}
      </g>)}
    </svg>
    <figcaption class="chart-axis"><span>60s ago</span><span>{points.length ? `${points.length} samples` : 'Collecting samples…'}</span><span>Now</span></figcaption>
  </figure>;
}
