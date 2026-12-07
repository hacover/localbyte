import type { Snapshot } from './api';

// Docker mark geometry from Simple Icons (CC0), rendered locally in the row color.
export function DockerIcon() {
  return <svg class="docker-icon" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" focusable="false">
    {[[11, 3.39], [5, 6.1], [8, 6.1], [11, 6.1], [2, 8.82], [5, 8.82], [8, 8.82], [11, 8.82], [13.8, 8.82]].map(([x, y]) => <rect x={x} y={y} width="2.49" height="2.26" rx="0.18" />)}
    <path d="M23.763 9.89c-.065-.051-.672-.51-1.954-.51-.338.001-.676.03-1.01.087-.248-1.7-1.653-2.53-1.716-2.566l-.344-.199-.226.327c-.284.438-.49.922-.612 1.43-.23.97-.09 1.882.403 2.661-.595.332-1.55.413-1.744.42H.751a.751.751 0 00-.75.748 11.376 11.376 0 00.692 4.062c.545 1.428 1.355 2.48 2.41 3.124 1.18.723 3.1 1.137 5.275 1.137.983.003 1.963-.086 2.93-.266a12.248 12.248 0 003.823-1.389c.98-.567 1.86-1.288 2.61-2.136 1.252-1.418 1.998-2.997 2.553-4.4h.221c1.372 0 2.215-.549 2.68-1.009.309-.293.55-.65.707-1.046l.098-.288Z" />
  </svg>;
}

/** Display only a confirmed ready selection, never an unapplied draft or request. */
export function fleetModel(env: Snapshot) {
  const active = env.server === 'ready' ? env.active : null;
  return {
    model: active ? env.models.find(model => model.id === active.model)?.path ?? active.model : 'None',
    preset: active?.version ?? 'None',
  };
}

export function FleetEnvironment({ env, stale }: { env: Snapshot; stale: boolean }) {
  const { model, preset } = fleetModel(env);
  const cached = stale ? ' (cached)' : '';
  const confirmed = env.server === 'ready' && env.active !== null;
  const selectionGlyph = confirmed ? stale ? '◷' : '✓' : '—';
  return <span class="fleet-environment" role="group" aria-label={`Environment ${env.environment}, service ${env.service}`}>
    <span class="fleet-state-pair">
      <span class={!stale && env.container === 'running' ? 'fleet-row-active' : undefined}><span class="fleet-glyph" aria-hidden="true"><DockerIcon /></span><span class="fleet-row-label">Container: </span>{env.container}{cached}</span>
      <span class={`fleet-server-state${!stale && env.server === 'ready' ? ' fleet-server-ready fleet-row-active' : ''}`}><span class="fleet-state-label">llama.cpp </span>{env.server}{cached}</span>
    </span>
    {confirmed ? <span class={`fleet-model${!stale ? ' fleet-row-active' : ''}`} title={`Loaded model: ${model}${cached}`}><span class="fleet-glyph" aria-hidden="true">{selectionGlyph}</span><span class="fleet-row-label">Model: </span>{model}{cached}</span> : <span class="fleet-model fleet-model-empty">No loaded model{cached}</span>}
    {confirmed && <span class={`fleet-preset${!stale ? ' fleet-row-active' : ''}`} title={`Confirmed preset: ${preset}${cached}`}><span class="fleet-glyph" aria-hidden="true">{selectionGlyph}</span><span class="fleet-row-label">Preset: </span>{preset}{cached}</span>}
  </span>;
}
