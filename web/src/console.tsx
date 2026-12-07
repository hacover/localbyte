import { useLayoutEffect, useRef, useState } from "preact/hooks";
import type { NodeSummary, PeerSnapshotResponse } from "./api";
import { inventoryStale, targetStale, type DashboardState } from "./freshness";
import { FleetEnvironment } from "./fleet";
import { InstallPanel } from "./install";
import { Icon } from "./ui";

export function ConsoleHeader({
  connected,
  state,
  now,
}: {
  connected: boolean;
  state: DashboardState;
  now: number;
}) {
  const stale = inventoryStale(state, now);
  const verifiedAt = state.inventoryHealth.succeededAt;
  const age =
    verifiedAt === undefined
      ? undefined
      : Math.max(0, Math.floor((now - verifiedAt) / 1000));
  return (
    <header class="topbar">
      <div class="brand">
        <span class="brand-mark" aria-hidden="true">
          <Icon name="terminal" />
        </span>
        <h1>
          localbyte
          <span class="brand-divider" aria-hidden="true">
            /
          </span>
          <span class="brand-product">console</span>
        </h1>
      </div>
      <div class="header-actions">
        <div class="connection-status">
          <span
            class={`badge ${connected ? "badge-online" : "badge-offline"}`}
            title="SSE is the update transport, not confirmation of current node state."
          >
            <span class="status-dot" aria-hidden="true" />
            {connected ? "SSE connected" : "SSE disconnected"}
          </span>
          <div class="refresh-row">
            <p
              class={stale ? "verification-stale" : "hint"}
              title={
                verifiedAt === undefined
                  ? "Awaiting the first authoritative inventory read"
                  : `Last successful inventory read: ${new Date(verifiedAt).toLocaleTimeString()}; 30s freshness deadline`
              }
            >
              {stale
                ? age === undefined
                  ? "Awaiting verification"
                  : `STALE · last verified ${age}s ago`
                : `Verified ${age}s ago`}
            </p>
          </div>
        </div>
        <InstallPanel />
      </div>
    </header>
  );
}

export function FleetNavigation({
  nodes,
  selectedId,
  state,
  now,
  onSelect,
}: {
  nodes: NodeSummary[];
  selectedId?: string;
  state: DashboardState;
  now: number;
  onSelect: (id: string) => void;
}) {
  const [query, setQuery] = useState("");
  const navigation = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    // Reveal the chosen card horizontally, never jump the document or retarget it.
    const revealSelection = () => {
      const nav = navigation.current;
      const selected = nav?.querySelector<HTMLElement>('[aria-pressed="true"]');
      if (!nav || !selected) return;
      const edge = nav.getBoundingClientRect();
      const card = selected.getBoundingClientRect();
      if (card.left < edge.left + 4)
        nav.scrollLeft -= edge.left + 4 - card.left;
      else if (card.right > edge.right - 4)
        nav.scrollLeft += card.right - edge.right + 4;
    };
    revealSelection();
    window.addEventListener("resize", revealSelection);
    return () => window.removeEventListener("resize", revealSelection);
  }, [selectedId, query, nodes.length]);
  const filtered = nodes.filter((node) =>
    `${node.name} ${node.node_id}`
      .toLowerCase()
      .includes(query.trim().toLowerCase()),
  );
  return (
    <div class="fleet">
      {(nodes.length > 4 || query) && (
        <div class="fleet-tools">
          <label class="fleet-search">
            <Icon name="search" />
            <span class="sr-only">Find workstation</span>
            <input
              type="search"
              placeholder="Find workstation…"
              value={query}
              onInput={(event) => setQuery(event.currentTarget.value)}
            />
          </label>
          <span class="hint">
            {filtered.length} / {nodes.length} workstations
          </span>
        </div>
      )}
      <div class="fleet-overview">
        <nav
          ref={navigation}
          class="node-summary-bar"
          style={{ "--fleet-count": Math.max(1, Math.min(filtered.length, 4)) }}
          aria-label="Fleet nodes"
          onKeyDown={(event) => {
            if (!["ArrowRight", "ArrowLeft", "Home", "End"].includes(event.key))
              return;
            const buttons = Array.from(
              event.currentTarget.querySelectorAll<HTMLButtonElement>(
                ".node-chip",
              ),
            );
            const current = buttons.indexOf(event.target as HTMLButtonElement);
            if (current < 0 || !buttons.length) return;
            event.preventDefault();
            const next =
              event.key === "Home"
                ? 0
                : event.key === "End"
                  ? buttons.length - 1
                  : (current +
                      (event.key === "ArrowRight" ? 1 : -1) +
                      buttons.length) %
                    buttons.length;
            buttons[next].focus();
            onSelect(buttons[next].dataset.nodeId!);
          }}
        >
          {filtered.map((node, index) => (
            <FleetNode
              key={node.node_id}
              node={node}
              snapshot={state.snapshots[node.node_id]}
              stale={targetStale(state, node.node_id, now)}
              selected={selectedId === node.node_id}
              tabbable={
                selectedId === node.node_id ||
                (!filtered.some(
                  (candidate) => candidate.node_id === selectedId,
                ) &&
                  index === 0)
              }
              onSelect={onSelect}
            />
          ))}
        </nav>
      </div>
      {!filtered.length && (
        <p class="fleet-empty" role="status">
          {nodes.length
            ? "No matching workstations. Clear the search to see all nodes."
            : "No workstations discovered yet."}
        </p>
      )}
    </div>
  );
}

function FleetNode({
  node,
  snapshot,
  stale,
  selected,
  tabbable,
  onSelect,
}: {
  node: NodeSummary;
  snapshot?: PeerSnapshotResponse;
  stale: boolean;
  selected: boolean;
  tabbable: boolean;
  onSelect: (id: string) => void;
}) {
  const snap = snapshot?.snapshot;
  const status = snapshot?.status ?? node.status;
  const indicator =
    status === "offline"
      ? "offline"
      : stale || status !== "online"
        ? "unverified"
        : "online";
  const label =
    indicator === "online"
      ? "Node reachable — verified"
      : indicator === "offline"
        ? "Node offline"
        : `Node ${status} — stale or unverified`;
  return (
    <button
      class="node-chip"
      data-node-id={node.node_id}
      aria-pressed={selected}
      tabIndex={tabbable ? 0 : -1}
      onClick={() => onSelect(node.node_id)}
    >
      <span class="node-chip-heading">
        <strong title={node.name || node.node_id}>
          {node.name || node.node_id}
        </strong>
        <span class="node-chip-status">
          <span class="node-role">{node.is_local ? "Local" : "Peer"}</span>
          <span
            class={`node-indicator node-indicator-${indicator}`}
            role="img"
            aria-label={label}
            title={label}
          />
        </span>
      </span>
      {snap?.environments.map((env) => (
        <FleetEnvironment key={env.environment} env={env} stale={stale} />
      ))}
      {!snap && <span class="fleet-model-empty">Snapshot unavailable</span>}
      {snap && !snap.environments.length && (
        <span class="fleet-model-empty">
          No inference environments configured
        </span>
      )}
    </button>
  );
}
