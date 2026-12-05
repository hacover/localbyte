import { render } from 'preact';
import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import {
  ApiRequestError,
  createRequestId,
  nodeActionPath,
  nodeOperationPath,
  nodeRequestPath,
  request,
  type LocalSnapshot,
  type NodeSummary,
  type Operation,
  type PeerSnapshotResponse,
  type PeerStatus,
  type Selection,
  type Snapshot,
} from './api';
import { ContainerControls } from './controls';
import { FleetEnvironment } from './fleet';
import { subscribeEvents } from './events';
import { MetricsPanel } from './metrics';
import { MetricHistory, type HistorySample } from './history';
import { DashboardReads, inventoryStale, targetStale, READ_POLL_MS } from './freshness';
import { SelectionControls } from './selection';
import { createSubmissionGuard, currentEnvironmentError, isOperationActive, OperationStatus } from './operation';

interface SelectionDraft {
  version?: string;
  model?: string;
}

interface TrackedSubmission {
  nodeId: string;
  requestId: string;
  projectId: string;
  scope: string;
  operation?: Operation;
  uncertain: boolean;
  message?: string;
}

function formatTimestamp(ts: number | null | undefined): string {
  if (ts === null || ts === undefined) return 'never';
  const ms = ts > 1e12 ? ts : ts * 1000;
  return new Date(ms).toLocaleTimeString();
}

function statusBadgeClass(status: PeerStatus): string {
  return `badge badge-${status}`;
}

function pickObservedOperation(
  polled: Operation | undefined,
  snapshot: LocalSnapshot | null | undefined,
): Operation | undefined {
  if (!polled) return undefined;
  const fromSnapshot = snapshot
    ? snapshot.projects
        .map(p => p.operation)
        .concat(snapshot.environments.map(e => e.operation))
        .find(o => o?.id === polled.id)
    : undefined;
  if (fromSnapshot && isOperationActive(polled.state) && !isOperationActive(fromSnapshot.state)) {
    return fromSnapshot;
  }
  return polled;
}

function extractOperation(payload: unknown): Operation | null {
  if (!payload || typeof payload !== 'object') return null;
  const record = payload as Record<string, unknown>;
  if ('operation' in record) {
    const inner = record.operation;
    if (inner && typeof inner === 'object' && 'id' in inner && 'state' in inner) {
      return inner as Operation;
    }
    return null;
  }
  if (typeof record.id === 'string' && typeof record.state === 'string') {
    return payload as Operation;
  }
  return null;
}

function EnvironmentView({
  nodeId,
  targetLabel,
  snapshot,
  blocked,
  draft,
  onDraftChange,
  act,
}: {
  nodeId: string;
  targetLabel: string;
  snapshot: Snapshot;
  blocked: boolean;
  draft?: SelectionDraft;
  onDraftChange: (key: string, patch: SelectionDraft) => void;
  act: (nodeId: string, path: string, projectId: string, selection?: Selection) => Promise<void>;
}) {
  const draftKey = `${nodeId}:${snapshot.environment}`;
  const chosenVersion = draft?.version ?? snapshot.version;
  const chosenModel =
    draft?.model ?? snapshot.models.find(m => m.path === snapshot.model)?.id ?? '';
  const valid =
    snapshot.versions.includes(chosenVersion) &&
    snapshot.models.some(m => m.id === chosenModel);
  const modelName = (id: string) => snapshot.models.find(m => m.id === id)?.path ?? id;
  const busy = blocked || snapshot.busy;
  const currentError = currentEnvironmentError(snapshot.error, snapshot.operation);
  const changed = !snapshot.active || snapshot.active.version !== chosenVersion || snapshot.active.model !== chosenModel;
  const startLabel = snapshot.server === 'ready'
    ? changed ? 'Switch model' : 'Restart inference'
    : snapshot.server === 'stopped' ? 'Start inference' : 'Start / switch inference — state unknown';

  return (
    <section class="env-card">
      <h3>
        Inference server · {snapshot.environment}
      </h3>
      <p class="node-meta">Target: {targetLabel} · project {snapshot.project} · service {snapshot.service}</p>
      <div class="running-now">
        <strong>llama.cpp: {snapshot.server}{snapshot.busy ? ' · busy' : ''}</strong>
        <p class="active-model">{snapshot.active ? modelName(snapshot.active.model) : 'No ready inference configuration confirmed.'}</p>
        {snapshot.active && <p class="node-meta">{snapshot.active.version}</p>}
        {snapshot.server === 'unknown' && <p class="hint">State unknown is not ready or stopped. Start performs the existing safety preflight.</p>}
      </div>
      <h4>Next launch {changed ? '· Not applied' : '· Matches confirmed selection'}</h4>
      <SelectionControls
        snapshot={snapshot}
        version={chosenVersion}
        model={chosenModel}
        busy={busy}
        onVersion={version => onDraftChange(draftKey, { version })}
        onModel={model => onDraftChange(draftKey, { model })}
      />
      {snapshot.inventory_error && <p role="alert">Inventory: {snapshot.inventory_error}</p>}
      {!valid && <p class="hint">Choose an available runtime preset and model before starting.</p>}
      {busy && <p class="hint" role="status">Controls unavailable: node not current, or a project request is pending / unresolved. Check node status and the latest request above.</p>}
      <div class="server-actions" role="group" aria-label={`Server controls for ${snapshot.environment} on node ${nodeId}`}>
      <button
        class="primary-button"
        disabled={busy || !valid}
        onClick={() =>
          void act(nodeId, nodeActionPath(nodeId, snapshot.environment, 'start'), snapshot.project, {
            version: chosenVersion,
            model: chosenModel,
          })
        }
      >
        {startLabel}
      </button>
      <button
        class="stop-button"
        disabled={busy}
        onClick={() =>
          void act(nodeId, nodeActionPath(nodeId, snapshot.environment, 'stop'), snapshot.project)
        }
      >
        Stop inference
      </button>
      </div>
      {snapshot.requested && <details><summary>Last requested selection (not confirmed active)</summary><p>Preset {snapshot.requested.version} · {modelName(snapshot.requested.model)}</p></details>}
      {currentError && <p role="alert">Environment error: {currentError}</p>}
      <OperationStatus operation={snapshot.operation} kind="inference" />
      {snapshot.runner?.diagnostics && (
        <details>
          <summary>Bounded runner diagnostics</summary>
          <pre>{snapshot.runner.diagnostics}</pre>
        </details>
      )}
    </section>
  );
}

function NodeCard({
  node,
  peerSnapshot,
  samples,
  unverified,
  readError,
  now,
  pending,
  drafts,
  onDraftChange,
  activeOperationProject,
  act,
}: {
  node: NodeSummary;
  peerSnapshot?: PeerSnapshotResponse;
  samples: HistorySample[];
  unverified: boolean;
  readError?: string;
  now: number;
  pending: boolean;
  drafts: Record<string, SelectionDraft>;
  onDraftChange: (key: string, patch: SelectionDraft) => void;
  activeOperationProject?: string;
  act: (nodeId: string, path: string, projectId: string, selection?: Selection) => Promise<void>;
}) {
  const effectiveStatus = peerSnapshot?.status ?? node.status;
  const effectiveStale = unverified || node.stale || (peerSnapshot?.stale ?? false);
  const effectiveLastSeen = peerSnapshot?.last_seen ?? node.last_seen;
  const effectiveError = readError ?? peerSnapshot?.error ?? node.error;
  const nodeBlocked = effectiveStale || effectiveStatus !== 'online';
  const snapshot = peerSnapshot?.snapshot ?? null;

  return (
    <section class={`node-card${nodeBlocked ? ' node-card-stale' : ''}`}>
      <header class="node-header">
        <div>
          <h2>{node.name || snapshot?.node || node.node_id}</h2>
          <details><summary>Node details</summary><p><code>{node.node_id}</code> · API {node.api_version}{node.endpoint ? ` · ${node.endpoint}` : ''}</p></details>
        </div>
        <p class="node-meta node-status-line">{node.is_local ? 'Local' : 'Peer'} - Node {effectiveStatus === 'online' ? 'reachable' : effectiveStatus}{effectiveStale ? ' (cached)' : ''} - observed {formatTimestamp(snapshot?.observed_at)}</p>
        <div class="badge-group">
          <span class="badge badge-role">{node.is_local ? 'local' : 'peer'}</span>
          <span class={statusBadgeClass(effectiveStatus)}>{effectiveStale ? `cached: ${effectiveStatus}` : effectiveStatus}</span>
          {effectiveStale && <span class="badge badge-stale">STALE</span>}
          <span class="badge badge-time">last seen: {formatTimestamp(effectiveLastSeen)}</span>
        </div>
      </header>

      {nodeBlocked && (
        <div class="stale-banner" role="alert">
          STALE / unverified — showing cached state from {formatTimestamp(snapshot?.observed_at)}. Commands disabled until refreshed. Nothing is queued.
          {effectiveError ? ` Details: ${effectiveError}` : ''}
        </div>
      )}

      {!nodeBlocked && effectiveError && <p role="alert">{effectiveError}</p>}

      {!snapshot ? (
        <p class="hint">Snapshot unavailable for this node.</p>
      ) : (
        <>
          {snapshot.environments.map(e => <EnvironmentView
            key={`${node.node_id}:${e.environment}`}
            nodeId={node.node_id}
            targetLabel={`${node.name || node.node_id} (${node.is_local ? 'Local' : 'Peer'})`}
            snapshot={e}
            blocked={nodeBlocked || pending || Boolean(snapshot.projects.find(p => p.id === e.project)?.busy) || activeOperationProject === e.project}
            draft={drafts[`${node.node_id}:${e.environment}`]}
            onDraftChange={onDraftChange}
            act={act}
          />)}
          <MetricsPanel
            metrics={snapshot.metrics}
            samples={samples}
            stale={effectiveStale}
            nodeStatus={effectiveStatus}
            now={now}
          />
          {snapshot.projects.map(project => {
            const projectBlocked =
              nodeBlocked ||
              pending ||
              project.busy ||
              activeOperationProject === project.id;
            return (
              <section key={project.id} class="project-card">
                <h3>Project {project.id}</h3>
                <OperationStatus operation={project.operation} kind="container" />
                <details>
                  <summary>Advanced service container controls · {project.id}</summary>
                  <p class="hint">Start prepares containers only, not inference. Stop first stops owned inference; containers are preserved.</p>
                  {project.services.map(service => <div key={service} class="env-group">
                    <p class="action-scope">Target: {node.name || node.node_id} ({node.is_local ? 'Local' : 'Peer'}) · project {project.id} · service {service}</p>
                    <ContainerControls nodeId={node.node_id} project={project} service={service} busy={projectBlocked} onAction={path => void act(node.node_id, path, project.id)} />
                  </div>)}
                </details>
                <details>
                  <summary>Project-wide controls · {project.id} · ALL SERVICES</summary>
                  <p class="action-scope">Target: {node.name || node.node_id} ({node.is_local ? 'Local' : 'Peer'}) · project {project.id} · ALL Compose services</p>
                  <p class="hint">{project.services.length} configured service(s), not a complete Compose inventory. These actions target all services in the Compose project. Start prepares containers only. Stop first stops owned inference across the project; containers are preserved.</p>
                  <ContainerControls nodeId={node.node_id} nodeLabel={`${node.name || node.node_id} (${node.is_local ? 'Local' : 'Peer'}) · ${node.node_id}`} project={project} busy={projectBlocked} onAction={path => void act(node.node_id, path, project.id)} />
                  <p class="node-meta">Compose {project.project_name} · {project.compose_file}</p>
                </details>
              </section>
            );
          })}
        </>
      )}
    </section>
  );
}

function App() {
  const [history] = useState(() => new MetricHistory());
  const [reads] = useState(() => new DashboardReads(state => {
    const time = Date.now();
    history.observe(state, time);
    setNow(time);
    setReadState(state);
  }));
  const [readState, setReadState] = useState(reads.state);
  const [now, setNow] = useState(Date.now);
  const nodesData = readState.inventory;
  const peerSnapshots = readState.snapshots;
  const [drafts, setDrafts] = useState<Record<string, SelectionDraft>>({});
  const [selectedNodeId, setSelectedNodeId] = useState<string>();
  const selectedId = selectedNodeId ?? nodesData?.local_node_id ?? nodesData?.nodes[0]?.node_id;
  const [sseConnected, setSseConnected] = useState(false);
  const [error, setError] = useState('');
  const [pending, setPending] = useState(false);
  const [checkingOutcome, setCheckingOutcome] = useState(false);
  const [trackedSubmission, setTrackedSubmission] = useState<TrackedSubmission>();
  const submissionGuard = useRef(createSubmissionGuard());

  const resync = useCallback(() => reads.refresh(), [reads]);

  useEffect(() => {
    return subscribeEvents('/api/v1/events', {
      onResync: resync,
      onConnection: setSseConnected,
    });
  }, [resync]);

  useEffect(() => {
    // Read recovery is independent of EventSource's transport state.
    const timer = setInterval(() => void resync(), READ_POLL_MS);
    const tick = () => {
      const time = Date.now();
      history.observe(reads.state, time);
      setNow(time);
    };
    const clock = setInterval(tick, 1000);
    const resume = () => { tick(); void resync(); };
    window.addEventListener('online', resume);
    document.addEventListener('visibilitychange', resume);
    return () => {
      clearInterval(timer);
      clearInterval(clock);
      window.removeEventListener('online', resume);
      document.removeEventListener('visibilitychange', resume);
    };
  }, [resync]);

  const activeSubOp = trackedSubmission?.operation;
  useEffect(() => {
    if (!trackedSubmission || !activeSubOp || !isOperationActive(activeSubOp.state)) {
      return;
    }
    const { nodeId, requestId } = trackedSubmission;
    const opId = activeSubOp.id;
    let alive = true;
    let inFlight = false;
    const timer = setInterval(() => {
      if (inFlight) return;
      inFlight = true;
      void (async () => {
        try {
          const nextOp = await request<Operation>(nodeOperationPath(nodeId, opId));
          if (!alive) return;
          setTrackedSubmission(prev =>
            prev && prev.requestId === requestId ? { ...prev, operation: nextOp } : prev,
          );
          if (!isOperationActive(nextOp.state)) {
            void resync();
          }
        } catch {
          // Keep operation state; SSE or next poll/resync will reconcile.
        } finally {
          inFlight = false;
        }
      })();
    }, 1500);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [trackedSubmission?.nodeId, trackedSubmission?.requestId, activeSubOp?.id, activeSubOp?.state, resync]);

  function handleDraftChange(key: string, patch: SelectionDraft) {
    setDrafts(prev => ({
      ...prev,
      [key]: { ...prev[key], ...patch },
    }));
  }

  async function act(
    nodeId: string,
    path: string,
    projectId: string,
    selection?: Selection,
  ) {
    // Evaluate the current clock and synchronous read store, not a rendered button
    // or a closure from before an async refresh failure / silent deadline expiry.
    if (targetStale(reads.state, nodeId, Date.now())) {
      setError('Command not sent: target status was STALE / unverified. Refresh status before submitting a new command. Nothing was queued.');
      return;
    }
    if (!submissionGuard.current.tryBegin()) {
      setError('New commands on all nodes are blocked until the current request is resolved. Use Check outcome if its outcome is uncertain.');
      return;
    }
    const environment = reads.state.snapshots[nodeId]?.snapshot?.environments.find(e =>
      path === nodeActionPath(nodeId, e.environment, 'start') || path === nodeActionPath(nodeId, e.environment, 'stop'));
    const target = reads.state.inventory?.nodes.find(node => node.node_id === nodeId);
    const scope = `${target?.name || nodeId} (${target?.is_local ? 'Local' : 'Peer'}) · project ${projectId}${environment ? ` · service ${environment.service} · inference ${environment.environment}` : ` · ${path}`}`;
    const requestId = createRequestId();
    setPending(true);
    setError('');
    setTrackedSubmission({ nodeId, requestId, projectId, scope, uncertain: false });
    try {
      const op = await request<Operation>(path, true, fetch, selection, requestId);
      submissionGuard.current.resolve();
      setTrackedSubmission({
        nodeId,
        requestId,
        projectId,
        scope,
        operation: op,
        uncertain: false,
      });
    } catch (e) {
      const isUncertain =
        !(e instanceof ApiRequestError) ||
        e.status === 504 ||
        e.code === 'peer_timeout_uncertain';
      if (isUncertain) {
        const detail = `${String(e)}. Outcome is uncertain; check outcome using request ID without re-sending.`;
        setTrackedSubmission({
          nodeId,
          requestId,
          projectId,
          scope,
          uncertain: true,
          message: detail,
        });
        setError(detail);
      } else {
        submissionGuard.current.resolve();
        setTrackedSubmission(undefined);
        setError(String(e));
      }
    } finally {
      setPending(false);
    }
  }

  async function checkOutcome() {
    if (!trackedSubmission) return;
    const { nodeId, requestId } = trackedSubmission;
    setCheckingOutcome(true);
    setError('');
    try {
      const res = await request<unknown>(nodeRequestPath(nodeId, requestId));
      const op = extractOperation(res);
      submissionGuard.current.resolve();
      if (op) {
        setTrackedSubmission(prev =>
          prev && prev.requestId === requestId
            ? { ...prev, operation: op, uncertain: false, message: undefined }
            : prev,
        );
      } else {
        setTrackedSubmission(prev =>
          prev && prev.requestId === requestId
            ? {
                ...prev,
                uncertain: false,
                message: `No active operation recorded for request ${requestId}.`,
              }
            : prev,
        );
      }
      void resync();
    } catch (e) {
      if (e instanceof ApiRequestError && e.status === 404) {
        submissionGuard.current.resolve();
        const msg = `No operation found for request ${requestId}; the request was not accepted by node ${nodeId}.`;
        setTrackedSubmission(prev =>
          prev && prev.requestId === requestId
            ? { ...prev, uncertain: false, message: msg }
            : prev,
        );
        void resync();
      } else {
        const msg = `Outcome check failed: ${String(e)}. You can try Check outcome again.`;
        setTrackedSubmission(prev =>
          prev && prev.requestId === requestId ? { ...prev, uncertain: true, message: msg } : prev,
        );
        setError(msg);
      }
    } finally {
      setCheckingOutcome(false);
    }
  }

  const observedOp = trackedSubmission
    ? pickObservedOperation(
        trackedSubmission.operation,
        peerSnapshots[trackedSubmission.nodeId]?.snapshot,
      )
    : undefined;

  const submissionSecondary = Boolean(trackedSubmission && !pending && !trackedSubmission.uncertain && !isOperationActive(observedOp?.state));
  const SubmissionPanel = submissionSecondary ? 'details' : 'section';

  return (
    <main>
      <a class="skip-link" href="#workspace">Skip to selected inference workspace</a>
      <header class="topbar">
        <div>
          <h1>localbyte</h1>
          <p class="node-meta">
            Inference workspace · trusted LAN only
          </p>
        </div>
        <div class="connection-status">
          <span class={`badge ${sseConnected ? 'badge-online' : 'badge-offline'}`}>
            {sseConnected ? 'SSE connected' : 'SSE disconnected'}
          </span>
          <div class="refresh-row"><p class={inventoryStale(readState, now) ? 'stale-banner' : 'hint'}>
        {inventoryStale(readState, now)
          ? 'STALE — commands disabled. Nothing is queued.'
          : `Verified ${Math.max(0, Math.floor((now - readState.inventoryHealth.succeededAt!) / 1000))}s ago`}
        {inventoryStale(readState, now) && readState.inventoryHealth.succeededAt !== undefined && ` · Last verified ${Math.max(0, Math.floor((now - readState.inventoryHealth.succeededAt) / 1000))}s ago`}
        {readState.inventoryHealth.error && ` · ${readState.inventoryHealth.error}`}
      </p>
      <button title="Read-only refresh; no commands are retried. Automatic reads every 10s; state expires after 30s." onClick={() => void resync()}>Refresh status</button></div>
        </div>
      </header>

      {nodesData && (
        <div class="fleet">
          <details class="fleet-overview" open><summary>Fleet overview · {nodesData.nodes.length} nodes</summary>
            <nav class="node-summary-bar" aria-label="Fleet nodes">
              {nodesData.nodes.map(node => {
                const snap = peerSnapshots[node.node_id]?.snapshot;
                const stale = targetStale(readState, node.node_id, now);
                const indicatorState = node.status === 'offline' ? 'offline' : stale || node.status !== 'online' ? 'unverified' : 'online';
                const indicatorLabel = indicatorState === 'online' ? 'Node reachable — verified' : indicatorState === 'offline' ? 'Node offline' : `Node ${node.status} — stale or unverified`;
                return <button key={node.node_id} class="node-chip" data-node-id={node.node_id} aria-pressed={selectedId === node.node_id} onClick={() => setSelectedNodeId(node.node_id)}>
                  <span class="node-chip-heading">
                    <strong>{node.name || node.node_id}</strong>
                    <span class="node-chip-status">
                      <span class="node-role">{node.is_local ? 'Local' : 'Peer'}</span>
                      <span class={`node-indicator node-indicator-${indicatorState}`} role="img" aria-label={indicatorLabel} title={indicatorLabel} />
                    </span>
                  </span>
                  {snap?.environments.map(env => <FleetEnvironment key={env.environment} env={env} stale={stale} />)}
                  {!snap && <span>Container / llama.cpp server: Unknown · snapshot unavailable</span>}
                </button>;
              })}
            </nav>
          </details>
        </div>
      )}

      {error && <p role="alert">{error}</p>}

      {trackedSubmission && (
        <SubmissionPanel
          class={`submission-banner${trackedSubmission.uncertain ? ' uncertain-banner' : ''}`}
          role="status"
          aria-live="polite"
        >
          {submissionSecondary && <summary>Last submitted request · {observedOp?.state ?? 'resolved'}</summary>}
          <h2>{trackedSubmission.uncertain ? 'Outcome uncertain — do not re-send' : pending ? 'Submitting request…' : isOperationActive(observedOp?.state) ? 'Operation in progress' : 'Latest request'}</h2>
          <p>
            Request <code>{trackedSubmission.requestId}</code> on node{' '}
            <code>{trackedSubmission.nodeId}</code> · {trackedSubmission.scope}
            {observedOp
              ? ` — Operation ${observedOp.id}: ${observedOp.action} (${observedOp.state})${observedOp.error ? ` — ${observedOp.error}` : ''}`
              : trackedSubmission.message
                ? ` — ${trackedSubmission.message}`
                : ' — submitting…'}
          </p>
          {!pending && !checkingOutcome && !trackedSubmission.uncertain && !isOperationActive(observedOp?.state) && (
            <button onClick={() => setTrackedSubmission(undefined)}>Dismiss result</button>
          )}
          {(pending || trackedSubmission.uncertain) && (
            <p class="hint">New commands on all nodes are blocked until this request is resolved. Checking the outcome never re-sends it.</p>
          )}
          {trackedSubmission.uncertain && (
            <button disabled={checkingOutcome} onClick={() => void checkOutcome()}>
              {checkingOutcome ? 'Checking outcome…' : 'Check outcome'}
            </button>
          )}
        </SubmissionPanel>
      )}

      <div id="workspace" tabIndex={-1} aria-label="Selected node inference workspace">
      {!nodesData ? (
        <p>Status unavailable / connecting…</p>
      ) : !nodesData.nodes.some(node => node.node_id === selectedId) ? <p role="status">Selected node is no longer in inventory. Choose another node; no commands have been sent.</p> : (
        nodesData.nodes.filter(node => node.node_id === selectedId).map(node => (
          <NodeCard
            key={node.node_id}
            node={node}
            peerSnapshot={peerSnapshots[node.node_id]}
            samples={history.nodes.get(node.node_id)?.samples ?? []}
            unverified={targetStale(readState, node.node_id, now)}
            readError={readState.snapshotHealth[node.node_id]?.error}
            now={now}
            pending={pending || Boolean(trackedSubmission?.uncertain)}
            drafts={drafts}
            onDraftChange={handleDraftChange}
            activeOperationProject={
              trackedSubmission?.nodeId === node.node_id &&
              (trackedSubmission.uncertain || isOperationActive(observedOp?.state))
                ? trackedSubmission.projectId
                : undefined
            }
            act={act}
          />
        ))
      )}

      </div>
    </main>
  );
}

render(<App />, document.getElementById('app')!);
