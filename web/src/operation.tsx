import type { Operation } from './api';

/** Synchronous latch: a second click cannot replace an unresolved request before rerender. */
export function createSubmissionGuard() {
  let unresolved = false;
  return {
    tryBegin(): boolean {
      if (unresolved) return false;
      unresolved = true;
      return true;
    },
    resolve(): void {
      unresolved = false;
    },
  };
}

export function isOperationActive(state?: string): boolean {
  return state === 'accepted' || state === 'running' || state === 'queued';
}

/** The snapshot can retain the last operation's error after live status recovers. */
export function currentEnvironmentError(error: string | null, operation: Operation | null): string | null {
  return error && operation && !isOperationActive(operation.state) && error === operation.error
    ? null
    : error;
}

/** Completed operations are history, not a diagnosis of the current server. */
export function OperationStatus({ operation, kind }: { operation: Operation | null; kind?: 'container' | 'inference' }) {
  if (!operation) return null;
  if (isOperationActive(operation.state)) {
    return <p class="operation-status" role="status">In progress: {operation.action} — {operation.state}</p>;
  }
  const action = operation.action.startsWith('project/')
    ? `project ${operation.action.split('/').at(-1)}` : operation.action;
  return (
    <details class="operation-history">
      <summary>Last {kind ? `${kind} ` : ''}operation: {action} — {operation.state} (history)</summary>
      <p class="hint">Historical result; current container and server status are shown above.</p>
      <p>Operation <code>{operation.id}</code> · action <code>{operation.action}</code></p>
      {operation.error && <p class="historical-error">{operation.error}</p>}
    </details>
  );
}
