import { render } from 'preact';
import { SelectionControls } from './selection';
import { ContainerControls } from './controls';
import { useEffect, useState } from 'preact/hooks';
import { request, actionPath, type LocalSnapshot, type Snapshot, type Operation, type Selection } from './api';
function EnvironmentView({ snapshot, blocked, act }: { snapshot: Snapshot; blocked: boolean; act: (path: string, selection?: Selection) => Promise<void> }) {
  const [version, setVersion] = useState('');
  const [model, setModel] = useState('');
  const chosenVersion = version || snapshot.version;
  const chosenModel = model || snapshot.models.find(m => m.path === snapshot.model)?.id || '';
  const valid = snapshot.versions.includes(chosenVersion) && snapshot.models.some(m => m.id === chosenModel);
  const modelName = (id: string) => snapshot.models.find(m => m.id === id)?.path ?? id;
  const busy = blocked || snapshot.busy;
  return <section>
    <h3>Environment {snapshot.environment} · project {snapshot.project} · service {snapshot.service}</h3>
    <SelectionControls snapshot={snapshot} version={chosenVersion} model={chosenModel} busy={busy} onVersion={setVersion} onModel={setModel} />
    {snapshot.inventory_error && <p role="alert">Inventory: {snapshot.inventory_error}</p>}
    {snapshot.requested && <p>Requested: {snapshot.requested.version} / {modelName(snapshot.requested.model)}</p>}
    <dl><dt>Container</dt><dd>{snapshot.container}</dd><dt>Server</dt><dd>{snapshot.server}{snapshot.busy ? ' (busy)' : ''}</dd></dl>
    <p>Active: {snapshot.active ? `${snapshot.active.version} / ${modelName(snapshot.active.model)}` : 'none confirmed ready'}</p>
    <button disabled={busy || !valid} onClick={() => void act(actionPath(snapshot.environment, 'start'), { version: chosenVersion, model: chosenModel })}>Start / switch server: {snapshot.environment}</button>
    <button disabled={busy} onClick={() => void act(actionPath(snapshot.environment, 'stop'))}>Stop server: {snapshot.environment} (keep container)</button>
    <p>Switching interrupts requests. Failure leaves the server stopped; no rollback.</p>
    {snapshot.operation && <p>Operation {snapshot.operation.id}: {snapshot.operation.action} — {snapshot.operation.state}</p>}
    {(snapshot.error || snapshot.operation?.error) && <p role="alert">{snapshot.error || snapshot.operation?.error}</p>}
    {snapshot.runner?.diagnostics && <details><summary>Bounded runner diagnostics</summary><pre>{snapshot.runner.diagnostics}</pre></details>}
  </section>;
}
function App() {
  const [snapshot, setSnapshot] = useState<LocalSnapshot>();
  const [error, setError] = useState('');
  const [pending, setPending] = useState(false);
  const [operation, setOperation] = useState<Operation>();
  const [operationProject, setOperationProject] = useState('');
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await request<LocalSnapshot>('/api/v1/local/snapshot');
        if (alive) setSnapshot(next);
      } catch (e) { if (alive) { setError(String(e)); setSnapshot(undefined); } }
      if (alive) timer = setTimeout(poll, 2000);
    };
    void poll();
    return () => { alive = false; clearTimeout(timer); };
  }, []);
  async function act(path: string, selection?: Selection) {
    setPending(true); setError('');
    const target = snapshot?.environments.find(e => path === actionPath(e.environment, 'start') || path === actionPath(e.environment, 'stop'))?.project
      ?? snapshot?.projects.find(p => path.startsWith(`/api/v1/local/projects/${encodeURIComponent(p.id)}/`))?.id ?? '';
    try { setOperation(await request<Operation>(path, true, fetch, selection)); setOperationProject(target); }
    catch (e) { setError(`${String(e)}. Outcome may be unknown; refresh status, do not blindly retry.`); }
    finally { setPending(false); }
  }
  // Reconcile the accepted operation through snapshots; never resubmit a mutation.
  const observed = snapshot?.projects.map(p => p.operation).concat(snapshot.environments.map(e => e.operation)).find(o => o?.id === operation?.id) ?? operation;
  return <main>
    <h1>localbyte</h1><p>Local projects, environments, versions and models · trusted LAN only</p>
    {error && <p role="alert">{error}</p>}
    {observed && <p>Last submitted operation {observed.id}: {observed.state} {observed.error}</p>}
    {!snapshot ? <p>Status unavailable / connecting…</p> : <>
      <h2>{snapshot.node}</h2>
      <p>Container Start never starts inference. Container Stop first stops owned servers; containers are preserved.</p>
      {snapshot.projects.map(project => <section key={project.id}>
        <h2>Project {project.id} · Compose {project.project_name}</h2>
        <p>{project.compose_file}</p>
        <ContainerControls project={project} busy={pending || project.busy || (observed?.state === 'running' && operationProject === project.id)} onAction={path => void act(path)} />
        {project.operation && <p>Operation {project.operation.id}: {project.operation.action} — {project.operation.state} {project.operation.error}</p>}
        {snapshot.environments.filter(e => e.project === project.id).map(e => <div key={e.environment}>
          <ContainerControls project={project} service={e.service} busy={pending || project.busy || (observed?.state === 'running' && operationProject === project.id)} onAction={path => void act(path)} />
          <EnvironmentView snapshot={e} blocked={pending || project.busy || (observed?.state === 'running' && operationProject === project.id)} act={act} />
        </div>)}
      </section>)}
    </>}
    <p>No automatic startup or retries. Server controls only signal runner-owned processes. Project Stop affects every service in its Compose project.</p>
  </main>;
}
render(<App />, document.getElementById('app')!);
