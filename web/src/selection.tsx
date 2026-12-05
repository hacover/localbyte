import type { Snapshot } from './api';
export function SelectionControls({ snapshot, version, model, busy, onVersion, onModel }: {
  snapshot: Snapshot; version: string; model: string; busy: boolean;
  onVersion: (id: string) => void; onModel: (id: string) => void;
}) {
  return <div class="selection-controls">
    <label>Runtime preset <select aria-label="Runtime preset" disabled={busy} value={version} onChange={e => onVersion(e.currentTarget.value)}>
      {snapshot.versions.map(v => <option key={v} value={v}>{v}</option>)}
    </select></label>
    <label>Model <select aria-label="Model" title={snapshot.models.find(m => m.id === model)?.path} disabled={busy} value={model} onChange={e => onModel(e.currentTarget.value)}>
      <option value="">Choose a model</option>
      {snapshot.models.map(m => <option key={m.id} value={m.id}>{m.path}{m.files.length > 1 ? ` (${m.files.length} shards)` : ''}</option>)}
    </select></label>
  </div>;
}
