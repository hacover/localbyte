import { render } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { request, actionPath, type Snapshot, type Operation } from './api';
function App() {
  const [snapshot, setSnapshot] = useState<Snapshot>();
  const [error, setError] = useState('');
  const [pending, setPending] = useState(false);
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
    try { setOperation(await request<Operation>(actionPath(snapshot.environment, action), true)); }
    catch (e) { setError(`${String(e)}. Outcome may be unknown; refresh status, do not blindly retry.`); }
    finally { setPending(false); }
  }
  const busy = pending || snapshot?.busy || operation?.state === 'running';
  return <main>
    <h1>localbyte</h1><p>One local configured model · trusted LAN only</p>
    {error && <p role="alert">{error}</p>}
    {!snapshot ? <p>Status unavailable / connecting…</p> : <section>
      <h2>{snapshot.node} / {snapshot.environment}</h2>
      <dl><dt>Configured version</dt><dd>{snapshot.version}</dd><dt>Configured model</dt><dd>{snapshot.model}</dd>
      <dt>Container</dt><dd>{snapshot.container}</dd><dt>Server</dt><dd>{snapshot.server}{snapshot.busy ? ' (busy)' : ''}</dd></dl>
      {snapshot.server === 'ready' && <p>Active: {snapshot.runner?.launch?.version} / {snapshot.runner?.launch?.model}</p>}
      <button disabled={busy || snapshot.server === 'ready' || snapshot.server === 'unhealthy'} onClick={() => void act('start')}>Start</button>
      <button disabled={busy} onClick={() => void act('stop')}>Stop server (keep container)</button>
      {operation && <p>Operation {operation.id}: {operation.action} — {operation.state}</p>}
      {(snapshot.error || operation?.error) && <p role="alert">{snapshot.error || operation?.error}</p>}
      {snapshot.runner?.diagnostics && <details><summary>Bounded runner diagnostics</summary><pre>{snapshot.runner.diagnostics}</pre></details>}
    </section>}
    <p>No automatic startup or retries. Stop controls only runner-owned processes.</p>
  </main>;
}
render(<App />, document.getElementById('app')!);
