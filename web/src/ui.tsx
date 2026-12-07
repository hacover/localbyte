import type { ComponentChildren } from "preact";

export type IconName =
  | "server"
  | "activity"
  | "cpu"
  | "memory"
  | "gpu"
  | "chevron"
  | "search"
  | "terminal"
  | "box"
  | "check"
  | "clock"
  | "network";
const paths: Record<IconName, string> = {
  server: "M4 3h16v7H4zM4 14h16v7H4zM7 6.5h.01M7 17.5h.01M11 6.5h6M11 17.5h6",
  activity: "M2 12h4l3-8 5 16 3-8h5",
  cpu: "M7 7h10v10H7zM10 10h4v4h-4zM9 3v4M15 3v4M9 17v4M15 17v4M3 9h4M3 15h4M17 9h4M17 15h4",
  memory: "M3 7h18v10H3zM6 17v3M10 17v3M14 17v3M18 17v3M7 10v4M12 10v4M17 10v4",
  gpu: "M3 5h17v13H3zM20 9h2v5h-2M6 18v3M9 18v3M7 9h6v5H7zM16 9v5",
  chevron: "m9 5 7 7-7 7",
  search: "M16 10a6 6 0 1 1-12 0 6 6 0 0 1 12 0Zm-1 5 6 6",
  terminal: "m5 7 5 5-5 5M13 17h6",
  box: "m12 3 9 5-9 5-9-5 9-5Zm-9 5v9l9 5 9-5V8M12 13v9",
  check: "m5 12 4 4L19 6",
  clock: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM12 7v5l3 2",
  network: "M9 3h6v5H9zM3 16h6v5H3zM15 16h6v5h-6zM12 8v4M6 16v-4h12v4",
};
export function Icon({
  name,
  class: className = "",
}: {
  name: IconName;
  class?: string;
}) {
  return (
    <svg
      class={`icon ${className}`}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="1.6"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      <path d={paths[name]} />
    </svg>
  );
}

export type Tone = "positive" | "warning" | "danger" | "neutral";
export function stateTone(state: string, cached = false): Tone {
  if (cached) return "warning";
  if (["ready", "running", "online", "available", "succeeded"].includes(state))
    return "positive";
  if (
    [
      "error",
      "failed",
      "offline",
      "conflict",
      "incompatible",
      "unhealthy",
    ].includes(state)
  )
    return "danger";
  if (
    [
      "unknown",
      "starting",
      "accepted",
      "queued",
      "probing",
      "unavailable",
    ].includes(state)
  )
    return "warning";
  return "neutral";
}
export function StatusBadge({
  state,
  cached = false,
  children,
}: {
  state: string;
  cached?: boolean;
  children?: ComponentChildren;
}) {
  return (
    <span class={`badge status-badge tone-${stateTone(state, cached)}`}>
      <span class="status-dot" aria-hidden="true" />
      {children ?? state}
      {cached ? " · cached" : ""}
    </span>
  );
}
export function formatTimestamp(ts: number | null | undefined): string {
  if (ts == null || !Number.isFinite(ts)) return "not observed";
  return new Date(ts > 1e12 ? ts : ts * 1000).toLocaleTimeString();
}
export function EmptyState({
  title,
  children,
}: {
  title: string;
  children?: ComponentChildren;
}) {
  return (
    <div class="empty-state" role="status">
      <Icon name="server" />
      <h3>{title}</h3>
      {children && <p>{children}</p>}
    </div>
  );
}
