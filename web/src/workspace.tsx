import type {
  NodeSummary,
  PeerSnapshotResponse,
  Selection,
  Snapshot,
} from "./api";
import { nodeActionPath } from "./api";
import { ContainerControls } from "./controls";
import { DockerIcon } from "./fleet";
import type { HistorySample } from "./history";
import { MetricsPanel } from "./metrics";
import {
  currentEnvironmentError,
  isOperationActive,
  OperationStatus,
} from "./operation";
import { SelectionControls } from "./selection";
import {
  EmptyState,
  formatTimestamp,
  Icon,
  StatusBadge,
  stateTone,
} from "./ui";

export interface SelectionDraft {
  version?: string;
  model?: string;
}
export type Act = (
  nodeId: string,
  path: string,
  projectId: string,
  selection?: Selection,
) => Promise<void>;

export function EnvironmentView({
  nodeId,
  snapshot,
  blockedReason,
  cached,
  draft,
  onDraftChange,
  act,
  showIdentity = false,
}: {
  nodeId: string;
  snapshot: Snapshot;
  blockedReason?: string;
  cached: boolean;
  draft?: SelectionDraft;
  onDraftChange: (key: string, patch: SelectionDraft) => void;
  act: Act;
  showIdentity?: boolean;
}) {
  const draftKey = `${nodeId}:${snapshot.environment}`;
  const active = snapshot.server === "ready" ? snapshot.active : null;
  const chosenVersion = draft?.version ?? active?.version ?? snapshot.version;
  const chosenModel =
    draft?.model ??
    active?.model ??
    snapshot.models.find((m) => m.path === snapshot.model)?.id ??
    "";
  const valid =
    snapshot.versions.includes(chosenVersion) &&
    snapshot.models.some((m) => m.id === chosenModel);
  const modelName = (id: string) =>
    snapshot.models.find((m) => m.id === id)?.path ?? id;
  const reason =
    blockedReason ||
    (snapshot.busy ? "A command is running in this environment." : undefined);
  const busy = Boolean(reason);
  const currentError = currentEnvironmentError(
    snapshot.error,
    snapshot.operation,
  );
  const changed =
    !active || active.version !== chosenVersion || active.model !== chosenModel;
  const startLabel =
    snapshot.server === "ready"
      ? changed
        ? "Switch model"
        : "Restart inference"
      : snapshot.server === "stopped"
        ? "Start inference"
        : "Start / switch inference — state unknown";
  const activeOperation =
    snapshot.operation && isOperationActive(snapshot.operation.state);

  return (
    <section
      class="env-card panel"
      aria-label={`Inference ${snapshot.environment} on node ${nodeId}, project ${snapshot.project}, service ${snapshot.service}`}
    >
      <header class="panel-header inference-header">
        <span class="panel-title">
          <Icon name="activity" />
          Inference
          {showIdentity && (
            <span class="environment-id">{snapshot.environment}</span>
          )}
        </span>
        <span
          class={`mini-state tone-${stateTone(snapshot.container, cached)}`}
          title={`Container ${snapshot.container}${cached ? " (cached)" : ""}`}
        >
          <DockerIcon />
          {snapshot.container}
          {cached ? " · cached" : ""}
        </span>
      </header>
      <div class={`running-now${cached ? " running-cached" : ""}`}>
        <strong
          class={`inference-status tone-${stateTone(snapshot.server, cached)}`}
        >
          <span class="status-dot" aria-hidden="true" />
          llama.cpp: {snapshot.server}
          {snapshot.busy ? " · busy" : ""}
          {cached ? " · cached" : ""}
        </strong>
        <p
          class={`active-model${active ? "" : " active-model-empty"}`}
          title={active ? modelName(active.model) : undefined}
        >
          {active
            ? modelName(active.model)
            : snapshot.server === "stopped"
              ? "No model loaded"
              : "No active model confirmed"}
        </p>
        {active && (
          <p class="node-meta active-preset">
            <Icon name="check" />
            {active.version}
          </p>
        )}
        {snapshot.server === "unknown" && (
          <p class="hint state-explanation">
            Ownership or readiness is unconfirmed. Start checks safety before
            launching.
          </p>
        )}
      </div>
      <div class="launch-heading">
        <h4>Next launch</h4>
        <span class={`draft-state${changed ? " draft-changed" : ""}`}>
          {changed ? "Not applied" : "Current selection"}
        </span>
      </div>
      <SelectionControls
        snapshot={snapshot}
        version={chosenVersion}
        model={chosenModel}
        busy={busy}
        onVersion={(version) => onDraftChange(draftKey, { version })}
        onModel={(model) => onDraftChange(draftKey, { model })}
      />
      {snapshot.inventory_error && (
        <p class="inline-alert" role="alert">
          Inventory: {snapshot.inventory_error}
        </p>
      )}
      {!valid && (
        <p class="hint validation-hint">
          Choose an available runtime preset and model.
        </p>
      )}
      {reason && (
        <p class="control-reason" role="status">
          <Icon name="clock" />
          {reason}
        </p>
      )}
      <div
        class="server-actions"
        role="group"
        aria-label={`Server controls for ${snapshot.environment} on node ${nodeId}`}
      >
        <button
          class="primary-button"
          disabled={busy || !valid}
          title={
            reason ??
            (!valid
              ? "Select an available preset and model first"
              : "Starts or replaces inference; switching interrupts current requests")
          }
          onClick={() =>
            void act(
              nodeId,
              nodeActionPath(nodeId, snapshot.environment, "start"),
              snapshot.project,
              { version: chosenVersion, model: chosenModel },
            )
          }
        >
          <Icon name="activity" />
          {startLabel}
        </button>
        <button
          class="stop-button"
          disabled={busy}
          title={
            reason ?? "Stops owned inference only; keeps its container running"
          }
          onClick={() =>
            void act(
              nodeId,
              nodeActionPath(nodeId, snapshot.environment, "stop"),
              snapshot.project,
            )
          }
        >
          Stop inference
        </button>
      </div>
      {currentError && (
        <p class="inline-alert" role="alert">
          Environment error: {currentError}
        </p>
      )}
      {activeOperation && (
        <OperationStatus operation={snapshot.operation} kind="inference" />
      )}
      {(snapshot.requested ||
        (snapshot.operation && !activeOperation) ||
        snapshot.runner?.diagnostics) && (
        <details class="inference-records">
          <summary>Activity &amp; diagnostics</summary>
          {snapshot.requested && (
            <details>
              <summary>Last requested selection</summary>
              <p class="hint">Not a confirmation of the active model.</p>
              <p>
                {snapshot.requested.version} ·{" "}
                {modelName(snapshot.requested.model)}
              </p>
            </details>
          )}
          {!activeOperation && (
            <OperationStatus operation={snapshot.operation} kind="inference" />
          )}
          {snapshot.runner?.diagnostics && (
            <details>
              <summary>Bounded runner diagnostics</summary>
              <pre>{snapshot.runner.diagnostics}</pre>
            </details>
          )}
        </details>
      )}
    </section>
  );
}

export function NodeCard({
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
  act: Act;
}) {
  const status = peerSnapshot?.status ?? node.status;
  const cached = unverified || node.stale || (peerSnapshot?.stale ?? false);
  const error = readError ?? peerSnapshot?.error ?? node.error;
  const nodeBlocked = cached || status !== "online";
  const snapshot = peerSnapshot?.snapshot ?? null;
  const reasonFor = (project: string, busy: boolean) =>
    nodeBlocked
      ? "Status is unverified. Commands resume after a fresh read."
      : pending
        ? "Awaiting request confirmation. Resolve the current request first."
        : busy || activeOperationProject === project
          ? "A command is in progress for this project."
          : undefined;
  return (
    <section class={`node-card${nodeBlocked ? " node-card-stale" : ""}`}>
      <header class="node-header">
        <div class="node-title">
          <span class="eyebrow">WORKSTATION</span>
          <h2>{node.name || snapshot?.node || node.node_id}</h2>
        </div>
        <div class="node-status-line">
          <StatusBadge state={status} cached={cached}>
            {status === "online" ? "Node reachable" : `Node ${status}`}
          </StatusBadge>
          <span class="node-meta">
            {node.is_local ? "Local" : "Peer"} · observed{" "}
            {formatTimestamp(snapshot?.observed_at)}
          </span>
        </div>
      </header>
      {nodeBlocked && (
        <div class="stale-banner" role="alert">
          <Icon name="clock" />
          <div>
            <strong>STALE / unverified — commands paused</strong>
            <p>
              Cached state from {formatTimestamp(snapshot?.observed_at)}.
              Nothing is queued.{error ? ` ${error}` : ""}
            </p>
          </div>
        </div>
      )}
      {!nodeBlocked && error && (
        <p class="inline-alert" role="alert">
          {error}
        </p>
      )}
      {!snapshot ? (
        <EmptyState title="Snapshot unavailable">
          Waiting for a verified observation from this workstation.
        </EmptyState>
      ) : (
        <>
          <div class="workspace-grid">
            <div class="inference-stack">
              {!snapshot.environments.length && (
                <EmptyState title="No inference environments">
                  This node has no configured inference controls.
                </EmptyState>
              )}
              {snapshot.environments.map((env) => (
                <EnvironmentView
                  key={`${node.node_id}:${env.environment}`}
                  nodeId={node.node_id}
                  snapshot={env}
                  cached={cached}
                  showIdentity={snapshot.environments.length > 1}
                  blockedReason={reasonFor(
                    env.project,
                    Boolean(
                      snapshot.projects.find(
                        (project) => project.id === env.project,
                      )?.busy,
                    ),
                  )}
                  draft={drafts[`${node.node_id}:${env.environment}`]}
                  onDraftChange={onDraftChange}
                  act={act}
                />
              ))}
            </div>
            <MetricsPanel
              metrics={snapshot.metrics}
              samples={samples}
              stale={cached}
              nodeStatus={status}
              now={now}
            />
            {snapshot.projects.length > 0 && (
              <section
                class="infrastructure-panel panel"
                aria-label="Container management"
              >
                <header class="panel-header">
                  <span class="panel-title">
                    <Icon name="box" />
                    Container management
                  </span>
                  <span class="subtle-label">Advanced</span>
                </header>
                {snapshot.projects.map((project) => {
                  const reason = reasonFor(project.id, project.busy);
                  return (
                    <section
                      key={project.id}
                      class="project-card"
                      aria-label={`Project ${project.id}`}
                    >
                      <div class="project-heading">
                        <h3>{project.id}</h3>
                        <span class="hint">
                          {project.services.length} configured service
                          {project.services.length === 1 ? "" : "s"}
                        </span>
                      </div>
                      <OperationStatus
                        operation={project.operation}
                        kind="container"
                      />
                      <details>
                        <summary>
                          Advanced service container controls · {project.id}
                        </summary>
                        <p class="hint">
                          Container start does not start inference. Stop first
                          stops owned inference; containers are preserved.
                        </p>
                        {reason && <p class="control-reason">{reason}</p>}
                        {project.services.map((service) => (
                          <div key={service} class="env-group">
                            <p class="action-scope">
                              Target: {node.name || node.node_id} (
                              {node.is_local ? "Local" : "Peer"}) · project{" "}
                              {project.id} · service {service}
                            </p>
                            <ContainerControls
                              nodeId={node.node_id}
                              project={project}
                              service={service}
                              busy={Boolean(reason)}
                              onAction={(path) =>
                                void act(node.node_id, path, project.id)
                              }
                            />
                          </div>
                        ))}
                      </details>
                      <details class="project-wide">
                        <summary>
                          Project-wide controls · {project.id} · ALL SERVICES
                        </summary>
                        <p class="action-scope">
                          Target: {node.name || node.node_id} (
                          {node.is_local ? "Local" : "Peer"}) · project{" "}
                          {project.id} · ALL Compose services
                        </p>
                        <p class="hint">
                          {project.services.length} configured service(s), not a
                          complete Compose inventory. These actions target all
                          services in the Compose project. Start prepares
                          containers only. Stop first stops owned inference
                          across the project; containers are preserved.
                        </p>
                        {reason && <p class="control-reason">{reason}</p>}
                        <ContainerControls
                          nodeId={node.node_id}
                          nodeLabel={`${node.name || node.node_id} (${node.is_local ? "Local" : "Peer"}) · ${node.node_id}`}
                          project={project}
                          busy={Boolean(reason)}
                          onAction={(path) =>
                            void act(node.node_id, path, project.id)
                          }
                        />
                        <p class="node-meta">
                          Compose {project.project_name} ·{" "}
                          {project.compose_file}
                        </p>
                      </details>
                    </section>
                  );
                })}
              </section>
            )}
          </div>
        </>
      )}
      <details class="node-details">
        <summary>Node details</summary>
        <dl>
          <dt>Node ID</dt>
          <dd>
            <code>{node.node_id}</code>
          </dd>
          <dt>API</dt>
          <dd>{node.api_version}</dd>
          <dt>Endpoint</dt>
          <dd>{node.endpoint ?? "This dashboard host"}</dd>
          <dt>Last seen</dt>
          <dd>{formatTimestamp(peerSnapshot?.last_seen ?? node.last_seen)}</dd>
        </dl>
      </details>
    </section>
  );
}
