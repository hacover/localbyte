import type { Snapshot } from './api';
export function SelectionControls({ snapshot, version, model, busy, onVersion, onModel }: {
  snapshot: Snapshot; version: string; model: string; busy: boolean;
  onVersion: (id: string) => void; onModel: (id: string) => void;
}) {
  return <div class="selection-controls">
    <label>Runtime preset <span class="hint field-help">Named launch configuration (executable, arguments, working directory and environment), not a software version. “installed” is a preset name.</span><select disabled={busy} value={version} onChange={e => onVersion(e.currentTarget.value)}>
      {snapshot.versions.map(v => <option key={v} value={v}>{v}</option>)}
    </select></label>
    <label>Model <span class="hint field-help">Choose model weights separately. Changes apply only when you start / switch the server.</span><select disabled={busy} value={model} onChange={e => onModel(e.currentTarget.value)}>
      <option value="">Choose a model</option>
      {snapshot.models.map(m => <option key={m.id} value={m.id}>{m.path}{m.files.length > 1 ? ` (${m.files.length} shards)` : ''}</option>)}
    </select></label>
  </div>;
}
