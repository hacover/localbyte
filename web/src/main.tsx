import { render } from 'preact';
import { SelectionControls } from './selection';
import { useEffect, useState } from 'preact/hooks';
import { request, actionPath, type Snapshot, type Operation } from './api';
function App() {
  const [snapshot, setSnapshot] = useState<Snapshot>();
  const [error, setError] = useState('');
  const [pending, setPending] = useState(false);
  const [version, setVersion] = useState('');
  const [model, setModel] = useState('');
  const [operation, setOperation] = useState<Operation>();
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await request<Snapshot>('/api/v1/local/snapshot');
        if (alive) { setSnapshot(next); setOperation(next.operation ?? undefined); setError(''); }
      } catch (e) { if (alive) { setError(String(e)); setSnapshot(undefined); } }
      if (alive) timer = setTimeout(poll, 2000);
    };
    void poll();
    return () => { alive = false; clearTimeout(timer); };
  }, []);
  async function act(action: 'start' | 'stop') {
    if (!snapshot) return;
    setPending(true); setError('');
    try { setOperation(await request<Operation>(actionPath(snapshot.environment, action), true, fetch,
      action === 'start' ? { version: chosenVersion, model: chosenModel } : undefined)); }
    catch (e) { setError(`${String(e)}. Outcome may be unknown; refresh status, do not blindly retry.`); }
    finally { setPending(false); }
  }
  const chosenVersion = version || snapshot?.version || '';
  const chosenModel = model || snapshot?.models.find(m => m.path === snapshot.model)?.id || '';
  const valid = snapshot?.versions.includes(chosenVersion) && snapshot.models.some(m => m.id === chosenModel);
  const modelName = (id: string) => snapshot?.models.find(m => m.id === id)?.path ?? id;
  const busy = pending || snapshot?.busy || operation?.state === 'running';
  return <main>
    <h1>localbyte</h1><p>Local versions and models · trusted LAN only</p>
    {error && <p role="alert">{error}</p>}
    {!snapshot ? <p>Status unavailable / connecting…</p> : <section>
      <h2>{snapshot.node} / {snapshot.environment}</h2>
      <SelectionControls snapshot={snapshot} version={chosenVersion} model={chosenModel} busy={!!busy} onVersion={setVersion} onModel={setModel} />
      {snapshot.inventory_error && <p role="alert">Inventory: {snapshot.inventory_error}</p>}
      {snapshot.requested && <p>Requested: {snapshot.requested.version} / {modelName(snapshot.requested.model)}</p>}
      <dl>
      <dt>Container</dt><dd>{snapshot.container}</dd><dt>Server</dt><dd>{snapshot.server}{snapshot.busy ? ' (busy)' : ''}</dd></dl>
      <p>Active: {snapshot.active ? `${snapshot.active.version} / ${modelName(snapshot.active.model)}` : 'none confirmed ready'}</p>
      <button disabled={busy || !valid} onClick={() => void act('start')}>Start / switch</button>
      <p>Switching interrupts active requests. Failure leaves the server stopped; no rollback.</p>
      <button disabled={busy} onClick={() => void act('stop')}>Stop server (keep container)</button>
      {operation && <p>Operation {operation.id}: {operation.action} — {operation.state}</p>}
      {(snapshot.error || operation?.error) && <p role="alert">{snapshot.error || operation?.error}</p>}
      {snapshot.runner?.diagnostics && <details><summary>Bounded runner diagnostics</summary><pre>{snapshot.runner.diagnostics}</pre></details>}
    </section>}
    <p>No automatic startup or retries. Stop controls only runner-owned processes.</p>
  </main>;
}
render(<App />, document.getElementById('app')!);
