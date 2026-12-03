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
import { subscribeEvents } from './events';
import { MetricsPanel } from './metrics';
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
  snapshot,
  blocked,
  draft,
  onDraftChange,
  act,
}: {
  nodeId: string;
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

  return (
    <section class="env-card">
      <h4>
        Inference server · {snapshot.environment}
      </h4>
      <p class="node-meta">Target: node <code>{nodeId}</code> · project {snapshot.project} · service {snapshot.service}</p>
      <SelectionControls
        snapshot={snapshot}
        version={chosenVersion}
        model={chosenModel}
        busy={busy}
        onVersion={version => onDraftChange(draftKey, { version })}
        onModel={model => onDraftChange(draftKey, { model })}
      />
      {snapshot.inventory_error && <p role="alert">Inventory: {snapshot.inventory_error}</p>}
      {snapshot.requested && (
        <p>
          Last requested: preset <strong>{snapshot.requested.version}</strong> · model {modelName(snapshot.requested.model)}
        </p>
      )}
      <dl>
        <dt>Container</dt>
        <dd>{snapshot.container}</dd>
        <dt>Server</dt>
        <dd>
          {snapshot.server}
          {snapshot.busy ? ' (busy)' : ''}
        </dd>
      </dl>
      <p>
        Confirmed active:{' '}
        {snapshot.active
          ? `preset ${snapshot.active.version} · model ${modelName(snapshot.active.model)}`
          : 'none confirmed ready'}
      </p>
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
        Start / switch server: {snapshot.environment}
      </button>
      <button
        class="stop-button"
        disabled={busy}
        onClick={() =>
          void act(nodeId, nodeActionPath(nodeId, snapshot.environment, 'stop'), snapshot.project)
        }
      >
        Stop server: {snapshot.environment} (keep container)
      </button>
      </div>
      <p class="hint">Server controls do not stop the container. Switching interrupts requests. Failure leaves the server stopped; no rollback.</p>
      {currentError && <p role="alert">Environment error: {currentError}</p>}
      <OperationStatus operation={snapshot.operation} />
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
          <p class="node-meta">
            <code>{node.node_id}</code> · API {node.api_version}
            {node.endpoint ? ` · ${node.endpoint}` : ''}
          </p>
        </div>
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
      <p class="target-note">All controls in this card target <strong>{node.name || node.node_id}</strong> (<code>{node.node_id}</code>) — {node.is_local ? 'this dashboard’s host' : 'remote peer, not the dashboard host'}.</p>

      {!snapshot ? (
        <p class="hint">Snapshot unavailable for this node.</p>
      ) : (
        <>
          <p class="hint">
            Last confirmed data: {formatTimestamp(snapshot.observed_at)}
            {snapshot.observed_at !== undefined && ` (${Math.max(0, Math.floor((now - (snapshot.observed_at > 1e12 ? snapshot.observed_at : snapshot.observed_at * 1000)) / 1000))}s ago; 30s deadline)`}
            {' · '}Container Start never starts
            inference. Container Stop first stops owned servers; containers are preserved.
          </p>
          <MetricsPanel
            metrics={snapshot.metrics}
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
                <h3>
                  Project {project.id} · Compose {project.project_name}
                </h3>
                <p class="node-meta">{project.compose_file}</p>
                <h4>Project containers · all services</h4>
                <p class="hint">Start prepares containers only, not inference. Stop first stops owned servers across this project; containers are preserved.</p>
                <ContainerControls
                  nodeId={node.node_id}
                  project={project}
                  busy={projectBlocked}
                  onAction={path => void act(node.node_id, path, project.id)}
                />
                <OperationStatus operation={project.operation} />
                {snapshot.environments
                  .filter(e => e.project === project.id)
                  .map(e => (
                    <div key={`${node.node_id}:${e.environment}`} class="env-group">
                      <h4>Service container · {e.service}</h4>
                      <ContainerControls
                        nodeId={node.node_id}
                        project={project}
                        service={e.service}
                        busy={projectBlocked}
                        onAction={path => void act(node.node_id, path, project.id)}
                      />
                      <EnvironmentView
                        nodeId={node.node_id}
                        snapshot={e}
                        blocked={projectBlocked}
                        draft={drafts[`${node.node_id}:${e.environment}`]}
                        onDraftChange={onDraftChange}
                        act={act}
                      />
                    </div>
                  ))}
              </section>
            );
          })}
        </>
      )}
    </section>
  );
}

function App() {
  const [reads] = useState(() => new DashboardReads(state => setReadState(state)));
  const [readState, setReadState] = useState(reads.state);
  const [now, setNow] = useState(Date.now);
  const nodesData = readState.inventory;
  const peerSnapshots = readState.snapshots;
  const [drafts, setDrafts] = useState<Record<string, SelectionDraft>>({});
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
    const clock = setInterval(() => setNow(Date.now()), 1000);
    const resume = () => { setNow(Date.now()); void resync(); };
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
    const requestId = createRequestId();
    setPending(true);
    setError('');
    setTrackedSubmission({ nodeId, requestId, projectId, uncertain: false });
    try {
      const op = await request<Operation>(path, true, fetch, selection, requestId);
      submissionGuard.current.resolve();
      setTrackedSubmission({
        nodeId,
        requestId,
        projectId,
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

  return (
    <main>
      <header class="topbar">
        <div>
          <h1>localbyte</h1>
          <p class="node-meta">
            Multi-node containers and inference servers · trusted LAN only
          </p>
        </div>
        <div class="badge-group">
          <span class={`badge ${sseConnected ? 'badge-online' : 'badge-offline'}`}>
            {sseConnected ? 'Update transport connected (not status verification)' : 'Update transport disconnected'}
          </span>
        </div>
      </header>

      <p class={inventoryStale(readState, now) ? 'stale-banner' : 'hint'}>
        {inventoryStale(readState, now) ? 'STALE / unverified inventory. Cached targets; commands disabled. Nothing is queued.' : 'Inventory verified'}
        {' · Last successful inventory read: '}{formatTimestamp(readState.inventoryHealth.succeededAt)}
        {readState.inventoryHealth.succeededAt !== undefined && ` (${Math.max(0, Math.floor((now - readState.inventoryHealth.succeededAt) / 1000))}s ago; 30s deadline)`}
        {readState.inventoryHealth.error && ` · ${readState.inventoryHealth.error}`}
      </p>
      <button onClick={() => void resync()}>Refresh status</button>
      <p class="hint">Read-only status retry; automatic reads every 10s. No commands are retried. State and metric samples expire after 30s.</p>

      {nodesData && (
        <nav class="node-summary-bar" aria-label="Fleet nodes">
          {nodesData.nodes.map(node => (
            <div key={node.node_id} class="node-chip">
              <strong>{node.name || node.node_id}</strong>
              <span class="badge badge-role">{node.is_local ? 'local' : 'peer'}</span>
              <span class={statusBadgeClass(node.status)}>{targetStale(readState, node.node_id, now) ? `cached: ${node.status}` : node.status}</span>
              {targetStale(readState, node.node_id, now) && <span class="badge badge-stale">STALE</span>}
              <span class="badge badge-time">{formatTimestamp(node.last_seen)}</span>
            </div>
          ))}
        </nav>
      )}

      {error && <p role="alert">{error}</p>}

      {trackedSubmission && (
        <section
          class={`submission-banner${trackedSubmission.uncertain ? ' uncertain-banner' : ''}`}
          role="status"
          aria-live="polite"
        >
          <h2>{trackedSubmission.uncertain ? 'Outcome uncertain — do not re-send' : pending ? 'Submitting request…' : isOperationActive(observedOp?.state) ? 'Operation in progress' : 'Latest request'}</h2>
          <p>
            Request <code>{trackedSubmission.requestId}</code> on node{' '}
            <code>{trackedSubmission.nodeId}</code>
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
        </section>
      )}

      {!nodesData ? (
        <p>Status unavailable / connecting…</p>
      ) : (
        nodesData.nodes.map(node => (
          <NodeCard
            key={node.node_id}
            node={node}
            peerSnapshot={peerSnapshots[node.node_id]}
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

      <p class="hint">
        No automatic startup or retries. Server controls only signal runner-owned processes. Project
        Stop affects every service in its Compose project.
      </p>
    </main>
  );
}

render(<App />, document.getElementById('app')!);
