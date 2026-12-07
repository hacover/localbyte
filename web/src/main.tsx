import { render } from "preact";
import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
  ApiRequestError,
  createRequestId,
  nodeActionPath,
  nodeOperationPath,
  nodeRequestPath,
  request,
  type LocalSnapshot,
  type Operation,
  type Selection,
} from "./api";
import { ConsoleHeader, FleetNavigation } from "./console";
import { subscribeEvents } from "./events";
import { MetricHistory } from "./history";
import {
  DashboardReads,
  inventoryStale,
  targetStale,
  READ_POLL_MS,
} from "./freshness";
import { createSubmissionGuard, isOperationActive } from "./operation";
import { EmptyState, Icon } from "./ui";
import { NodeCard, type SelectionDraft } from "./workspace";

interface TrackedSubmission {
  nodeId: string;
  requestId: string;
  projectId: string;
  scope: string;
  operation?: Operation;
  uncertain: boolean;
  message?: string;
}
function pickObservedOperation(
  polled: Operation | undefined,
  snapshot: LocalSnapshot | null | undefined,
): Operation | undefined {
  if (!polled) return undefined;
  const fromSnapshot = snapshot
    ? snapshot.projects
        .map((project) => project.operation)
        .concat(snapshot.environments.map((env) => env.operation))
        .find((operation) => operation?.id === polled.id)
    : undefined;
  return fromSnapshot &&
    isOperationActive(polled.state) &&
    !isOperationActive(fromSnapshot.state)
    ? fromSnapshot
    : polled;
}
function extractOperation(payload: unknown): Operation | null {
  if (!payload || typeof payload !== "object") return null;
  const record = payload as Record<string, unknown>;
  if ("operation" in record) {
    const inner = record.operation;
    return inner &&
      typeof inner === "object" &&
      "id" in inner &&
      "state" in inner
      ? (inner as Operation)
      : null;
  }
  return typeof record.id === "string" && typeof record.state === "string"
    ? (payload as Operation)
    : null;
}

function App() {
  const [history] = useState(() => new MetricHistory());
  const [reads] = useState(
    () =>
      new DashboardReads((state) => {
        const time = Date.now();
        history.observe(state, time);
        setNow(time);
        setReadState(state);
      }),
  );
  const [readState, setReadState] = useState(reads.state);
  const [now, setNow] = useState(Date.now);
  const nodesData = readState.inventory;
  const peerSnapshots = readState.snapshots;
  const [drafts, setDrafts] = useState<Record<string, SelectionDraft>>({});
  const [selectedNodeId, setSelectedNodeId] = useState<string>();
  const selectedId =
    selectedNodeId ?? nodesData?.local_node_id ?? nodesData?.nodes[0]?.node_id;
  const [sseConnected, setSseConnected] = useState(false);
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const [checkingOutcome, setCheckingOutcome] = useState(false);
  const [trackedSubmission, setTrackedSubmission] =
    useState<TrackedSubmission>();
  const submissionGuard = useRef(createSubmissionGuard());
  const resync = useCallback(() => reads.refresh(), [reads]);

  useEffect(
    () =>
      subscribeEvents("/api/v1/events", {
        onResync: resync,
        onConnection: setSseConnected,
      }),
    [resync],
  );
  useEffect(() => {
    // Read verification is independent of EventSource transport connection.
    const timer = setInterval(() => void resync(), READ_POLL_MS);
    const tick = () => {
      const time = Date.now();
      history.observe(reads.state, time);
      setNow(time);
    };
    const clock = setInterval(tick, 1000);
    const resume = () => {
      tick();
      void resync();
    };
    window.addEventListener("online", resume);
    document.addEventListener("visibilitychange", resume);
    return () => {
      clearInterval(timer);
      clearInterval(clock);
      window.removeEventListener("online", resume);
      document.removeEventListener("visibilitychange", resume);
    };
  }, [resync]);

  const activeSubOp = trackedSubmission?.operation;
  useEffect(() => {
    if (
      !trackedSubmission ||
      !activeSubOp ||
      !isOperationActive(activeSubOp.state)
    )
      return;
    const { nodeId, requestId } = trackedSubmission;
    const opId = activeSubOp.id;
    let alive = true,
      inFlight = false;
    const timer = setInterval(() => {
      if (inFlight) return;
      inFlight = true;
      void (async () => {
        try {
          const nextOp = await request<Operation>(
            nodeOperationPath(nodeId, opId),
          );
          if (!alive) return;
          setTrackedSubmission((previous) =>
            previous && previous.requestId === requestId
              ? { ...previous, operation: nextOp }
              : previous,
          );
          if (!isOperationActive(nextOp.state)) void resync();
        } catch {
          /* SSE/read recovery may reconcile; never replay a command. */
        } finally {
          inFlight = false;
        }
      })();
    }, 1500);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [
    trackedSubmission?.nodeId,
    trackedSubmission?.requestId,
    activeSubOp?.id,
    activeSubOp?.state,
    resync,
  ]);

  function handleDraftChange(key: string, patch: SelectionDraft) {
    setDrafts((previous) => ({
      ...previous,
      [key]: { ...previous[key], ...patch },
    }));
  }
  async function act(
    nodeId: string,
    path: string,
    projectId: string,
    selection?: Selection,
  ) {
    // Synchronous authoritative read store + current time, never a render-time closure.
    if (targetStale(reads.state, nodeId, Date.now())) {
      setError(
        "Command not sent: target status was STALE / unverified. Wait for automatic status verification before submitting a new command. Nothing was queued.",
      );
      return;
    }
    if (!submissionGuard.current.tryBegin()) {
      setError(
        "New commands on all nodes are blocked until the current request is resolved. Use Check outcome if its outcome is uncertain.",
      );
      return;
    }
    const environment = reads.state.snapshots[
      nodeId
    ]?.snapshot?.environments.find(
      (env) =>
        path === nodeActionPath(nodeId, env.environment, "start") ||
        path === nodeActionPath(nodeId, env.environment, "stop"),
    );
    const target = reads.state.inventory?.nodes.find(
      (node) => node.node_id === nodeId,
    );
    const scope = `${target?.name || nodeId} (${target?.is_local ? "Local" : "Peer"}) · project ${projectId}${environment ? ` · service ${environment.service} · inference ${environment.environment}` : ` · ${path}`}`;
    const requestId = createRequestId();
    setPending(true);
    setError("");
    setTrackedSubmission({
      nodeId,
      requestId,
      projectId,
      scope,
      uncertain: false,
    });
    try {
      const op = await request<Operation>(
        path,
        true,
        fetch,
        selection,
        requestId,
      );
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
      const uncertain =
        !(e instanceof ApiRequestError) ||
        e.status === 504 ||
        e.code === "peer_timeout_uncertain";
      if (uncertain) {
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
    setError("");
    try {
      const op = extractOperation(
        await request<unknown>(nodeRequestPath(nodeId, requestId)),
      );
      submissionGuard.current.resolve();
      setTrackedSubmission((previous) =>
        previous && previous.requestId === requestId
          ? op
            ? {
                ...previous,
                operation: op,
                uncertain: false,
                message: undefined,
              }
            : {
                ...previous,
                uncertain: false,
                message: `No active operation recorded for request ${requestId}.`,
              }
          : previous,
      );
      void resync();
    } catch (e) {
      if (e instanceof ApiRequestError && e.status === 404) {
        submissionGuard.current.resolve();
        const message = `No operation found for request ${requestId}; the request was not accepted by node ${nodeId}.`;
        setTrackedSubmission((previous) =>
          previous && previous.requestId === requestId
            ? { ...previous, uncertain: false, message }
            : previous,
        );
        void resync();
      } else {
        const message = `Outcome check failed: ${String(e)}. You can try Check outcome again.`;
        setTrackedSubmission((previous) =>
          previous && previous.requestId === requestId
            ? { ...previous, uncertain: true, message }
            : previous,
        );
        setError(message);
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
  const submissionSecondary = Boolean(
    trackedSubmission &&
      !pending &&
      !trackedSubmission.uncertain &&
      !isOperationActive(observedOp?.state),
  );
  const SubmissionPanel = submissionSecondary ? "details" : "section";
  const staleInventory = inventoryStale(readState, now);

  return (
    <main class="console-shell">
      <a class="skip-link" href="#workspace">
        Skip to selected inference workspace
      </a>
      <ConsoleHeader connected={sseConnected} state={readState} now={now} />
      {staleInventory && nodesData && (
        <div class="stale-banner inventory-alert" role="alert">
          <Icon name="network" />
          <div>
            <strong>STALE — commands disabled. Nothing is queued.</strong>
            <p>
              {readState.inventoryHealth.error ??
                "Inventory verification expired. Waiting for an authoritative read."}
            </p>
          </div>
        </div>
      )}
      {nodesData && (
        <FleetNavigation
          nodes={nodesData.nodes}
          selectedId={selectedId}
          state={readState}
          now={now}
          onSelect={setSelectedNodeId}
        />
      )}
      {error &&
        (!trackedSubmission?.uncertain ||
          error !== trackedSubmission.message) && (
          <p class="inline-alert command-error" role="alert">
            {error}
          </p>
        )}
      {trackedSubmission && (
        <SubmissionPanel
          class={`submission-banner${trackedSubmission.uncertain ? " uncertain-banner" : ""}`}
          role="status"
          aria-live="polite"
        >
          {submissionSecondary && (
            <summary>
              Last submitted request · {observedOp?.state ?? "resolved"}
            </summary>
          )}
          <h2>
            {trackedSubmission.uncertain
              ? "Outcome uncertain — do not re-send"
              : pending
                ? "Submitting request…"
                : isOperationActive(observedOp?.state)
                  ? "Operation in progress"
                  : "Latest request"}
          </h2>
          <p class="request-scope">{trackedSubmission.scope}</p>
          <p class="request-detail">
            Request <code>{trackedSubmission.requestId}</code> on node{" "}
            <code>{trackedSubmission.nodeId}</code>
            {observedOp
              ? ` — Operation ${observedOp.id}: ${observedOp.action} (${observedOp.state})${observedOp.error ? ` — ${observedOp.error}` : ""}`
              : trackedSubmission.message
                ? ` — ${trackedSubmission.message}`
                : " — submitting…"}
          </p>
          {!pending &&
            !checkingOutcome &&
            !trackedSubmission.uncertain &&
            !isOperationActive(observedOp?.state) && (
              <button onClick={() => setTrackedSubmission(undefined)}>
                Dismiss result
              </button>
            )}
          {(pending || trackedSubmission.uncertain) && (
            <p class="hint">
              New commands on all nodes are blocked until this request is
              resolved. Checking the outcome never re-sends it.
            </p>
          )}
          {trackedSubmission.uncertain && (
            <button
              disabled={checkingOutcome}
              onClick={() => void checkOutcome()}
            >
              {checkingOutcome ? "Checking outcome…" : "Check outcome"}
            </button>
          )}
        </SubmissionPanel>
      )}
      <div
        id="workspace"
        tabIndex={-1}
        aria-label="Selected node inference workspace"
      >
        {!nodesData ? (
          <EmptyState title="Connecting to workstations">
            Waiting for a verified inventory. Commands are unavailable.
          </EmptyState>
        ) : !nodesData.nodes.some((node) => node.node_id === selectedId) ? (
          <EmptyState title="Selected node unavailable">
            Selected node is no longer in inventory. Choose another node; no
            commands have been sent.
          </EmptyState>
        ) : (
          nodesData.nodes
            .filter((node) => node.node_id === selectedId)
            .map((node) => (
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
                  (trackedSubmission.uncertain ||
                    isOperationActive(observedOp?.state))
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
render(<App />, document.getElementById("app")!);
